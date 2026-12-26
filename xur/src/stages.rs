//! Listings of what the compiler's stages make of a program, as text: the
//! token table of a file and the bytecode of a program's root module. The
//! command line's `xur debug` prints them and an embedder can show them.

use std::fmt::Write;

use xur_bytecode::{ItemIndex, ItemRef};
use xur_parser::Token;
use xur_resolve::Program;
use xur_span::SourceFile;

/// One row per token of `file`: its position, its kind, and the source text
/// it covers.
pub fn token_table(file: &SourceFile, tokens: &[Token<'_>]) -> String {
    let mut table = String::new();
    for token in tokens {
        let position = file.line_col(token.span.start).to_string();
        let kind = token.kind.to_string();
        writeln!(table, "{position:<8} {kind:<10} {}", file.slice(token.span))
            .expect("writing to a String cannot fail");
    }
    table
}

/// The bytecode of every function and constant of `program`'s root module,
/// in source order, as the VM runs it.
pub fn bytecode_listing(program: &Program) -> String {
    let items = ItemIndex::new(program);
    let root = program.krate.root;
    let mut defs: Vec<_> = items
        .iter()
        .filter_map(|(def, item)| match item {
            ItemRef::Fn { item, module, .. } if module == root => Some((item.body.span, def)),
            ItemRef::Const { item, module } if module == root => Some((item.expr.span, def)),
            _ => None,
        })
        .collect();
    defs.sort_by_key(|(span, _)| span.start);
    let mut listing = String::new();
    for (_, def) in defs {
        if let Some((mut function, _)) = xur_bytecode::lower(program, &items, def) {
            // The code as the VM runs it.
            xur_bytecode::fold_copies(&mut function);
            xur_bytecode::hoist_constants(&mut function);
            writeln!(
                listing,
                "{}",
                xur_bytecode::display_function(&function, program.resolutions())
            )
            .expect("writing to a String cannot fail");
        }
    }
    listing
}

#[cfg(test)]
mod tests {
    use xur_parser::Lexer;
    use xur_span::SourceMap;

    use super::token_table;

    #[test]
    fn token_table_rows() {
        let file = SourceMap::new().add_file("test.xur", "let x =\n  \"hi\";");
        let (tokens, _) = Lexer::for_file(&file).tokenise();
        assert_eq!(
            token_table(&file, &tokens),
            "1:1      let        let\n\
             1:5      <ident>    x\n\
             1:7      =          =\n\
             2:3      <string>   \"hi\"\n\
             2:7      ;          ;\n\
             2:8      <eof>      \n"
        );
    }
}
