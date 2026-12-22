//! `xur debug ...`: dump the output of individual compiler stages.

use std::io::{self, BufWriter, Write};

use anyhow::Result;
use xur_ast::NodeIdGen;
use xur_bytecode::{ItemIndex, ItemRef};
use xur_errors::Diag;
use xur_parser::{Lexer, Token};
use xur_resolve::{Crate, Res, Resolutions};
use xur_span::{SourceFile, SourceMap};

use crate::load::{fail_on_errors, load_program};
use crate::source::ProgramSource;
use xur::cli::DebugCommand;

pub fn run(command: DebugCommand) -> Result<()> {
    let source = |file| ProgramSource::from_argument(Some(file));
    match command {
        DebugCommand::Tokens { file } => tokens(&source(file)?),
        DebugCommand::Ast { file } => ast(&source(file)?),
        DebugCommand::Resolve { file } => resolve(&source(file)?),
        DebugCommand::Bytecode { file } => bytecode(&source(file)?),
        DebugCommand::Api { json } => super::api::print(json),
        DebugCommand::Jit { file, function, ir } => {
            super::debug_jit::jit(&source(file)?, function.as_deref(), ir)
        }
    }
}

/// Prints one row per token: position, kind, and the source text it covers.
fn tokens(source: &ProgramSource) -> Result<()> {
    let mut source_map = SourceMap::new();
    let file = source.load(&mut source_map)?;
    let (tokens, errors) = Lexer::for_file(&file).tokenise();

    let mut out = BufWriter::new(io::stdout().lock());
    ignore_broken_pipe(write_token_table(&mut out, &file, &tokens))?;

    let diags: Vec<_> = errors.into_iter().map(Diag::from).collect();
    fail_on_errors(&source_map, &file.name, diags, "lex")
}

/// Prints the module's syntax tree, like rustc's `-Zunpretty=ast-tree`.
/// The tree is printed even when there are errors, with `Err` nodes where
/// parsing failed.
fn ast(source: &ProgramSource) -> Result<()> {
    let mut source_map = SourceMap::new();
    let file = source.load(&mut source_map)?;
    let (module, diags) = xur_parser::parse_file(&file, &mut NodeIdGen::default());

    let mut out = BufWriter::new(io::stdout().lock());
    ignore_broken_pipe(writeln!(out, "{module:#?}").and_then(|()| out.flush()))?;

    fail_on_errors(&source_map, &file.name, diags, "parse")
}

/// Loads the program `source` is the root of and prints, for each module,
/// every path and identifier pattern with what it resolves to.
fn resolve(source: &ProgramSource) -> Result<()> {
    let (program, _, diags) = load_program(source)?;
    let krate = &program.krate;

    let mut out = BufWriter::new(io::stdout().lock());
    ignore_broken_pipe(write_resolutions(&mut out, krate, program.resolutions()))?;

    let root = &krate.module(krate.root).path.display().to_string();
    fail_on_errors(&krate.source_map, root, diags, "resolve")
}

/// One row per name, module by module (the prelude is left out):
/// position, the name as written, and what it resolves to.
fn write_resolutions(
    out: &mut impl Write,
    krate: &Crate,
    resolutions: &Resolutions,
) -> io::Result<()> {
    let source_map = &krate.source_map;
    let prelude = krate.prelude.map(|idx| krate.module(idx));
    let in_prelude = |module: &xur_resolve::LoadedModule| {
        prelude.is_some_and(|prelude| std::ptr::eq(module, prelude))
    };
    for module in krate.modules.iter().filter(|m| !in_prelude(m)) {
        for name in xur_resolve::names(&module.ast) {
            let position = source_map.describe_pos(name.span);
            let text = source_map.slice(name.span);
            let meaning = match resolutions.resolution_of(name.id) {
                Some(Res::Local(id)) if id == name.id => "new local".to_owned(),
                Some(res) => resolutions
                    .describe(res, source_map)
                    .unwrap_or_else(|| "unknown".to_owned()),
                None => "unresolved".to_owned(),
            };
            writeln!(out, "{position:<22} {text:<28} {meaning}")?;
        }
    }
    out.flush()
}

fn write_token_table(
    out: &mut impl Write,
    file: &SourceFile,
    tokens: &[Token<'_>],
) -> io::Result<()> {
    for token in tokens {
        let position = file.line_col(token.span.start).to_string();
        let kind = token.kind.to_string();
        writeln!(out, "{position:<8} {kind:<10} {}", file.slice(token.span))?;
    }
    out.flush()
}

/// Treats a closed stdout (e.g. `xur debug tokens f.xur | head`) as success.
fn ignore_broken_pipe(result: io::Result<()>) -> io::Result<()> {
    match result {
        Err(error) if error.kind() == io::ErrorKind::BrokenPipe => Ok(()),
        result => result,
    }
}

/// Lowers every function and constant of the root module and lists their
/// bytecode, in source order.
fn bytecode(source: &ProgramSource) -> Result<()> {
    let (program, _, diags) = load_program(source)?;
    let root = source.name();
    fail_on_errors(&program.krate.source_map, &root, diags, "compile")?;

    let items = ItemIndex::new(&program);
    let mut defs: Vec<_> = items
        .iter()
        .filter_map(|(def, item)| match item {
            ItemRef::Fn { item, module, .. } if module == program.krate.root => {
                Some((item.body.span, def))
            }
            ItemRef::Const { item, module } if module == program.krate.root => {
                Some((item.expr.span, def))
            }
            _ => None,
        })
        .collect();
    defs.sort_by_key(|(span, _)| span.start);

    let mut out = BufWriter::new(io::stdout().lock());
    let listings = defs
        .into_iter()
        .filter_map(|(_, def)| xur_bytecode::lower(&program, &items, def))
        // The code as the VM runs it.
        .map(|(mut function, _)| {
            xur_bytecode::fold_copies(&mut function);
            function
        });
    let write = |out: &mut BufWriter<_>| -> io::Result<()> {
        for function in listings {
            writeln!(
                out,
                "{}",
                xur_bytecode::display_function(&function, program.resolutions())
            )?;
        }
        out.flush()
    };
    ignore_broken_pipe(write(&mut out))?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn token_table_rows() {
        let file = SourceMap::new().add_file("test.xur", "let x =\n  \"hi\";");
        let (tokens, _) = Lexer::for_file(&file).tokenise();
        let mut out = Vec::new();
        write_token_table(&mut out, &file, &tokens).unwrap();
        assert_eq!(
            String::from_utf8(out).unwrap(),
            "1:1      let        let\n\
             1:5      <ident>    x\n\
             1:7      =          =\n\
             2:3      <string>   \"hi\"\n\
             2:7      ;          ;\n\
             2:8      <eof>      \n"
        );
    }
}
