//! Listings of the compiler's stages for one file: tokens, syntax tree,
//! bytecode.

use std::io;
use std::sync::Arc;

use xur::ast::NodeIdGen;
use xur::bytecode::{ItemIndex, ItemRef};
use xur::errors::{Diag, Level};
use xur::parser::Lexer;
use xur::span::SourceMap;

use crate::vfs::normalize;

use super::Session;
use super::output::{Inspection, diagnostics};

impl Session {
    /// One row per token: position, kind, and the text it covers.
    pub fn tokens(&self, path: &str) -> Inspection {
        self.with_file(path, |source_map, file| {
            let (tokens, errors) = Lexer::for_file(file).tokenise();
            let mut text = String::new();
            for token in &tokens {
                let position = file.line_col(token.span.start).to_string();
                let kind = token.kind.to_string();
                text.push_str(&format!(
                    "{position:<8} {kind:<10} {}\n",
                    file.slice(token.span)
                ));
            }
            let diags: Vec<Diag> = errors.into_iter().map(Diag::from).collect();
            Inspection {
                text,
                diagnostics: diagnostics(source_map, &diags),
            }
        })
    }

    /// The module's syntax tree, with `Err` nodes where parsing failed.
    pub fn ast(&self, path: &str) -> Inspection {
        self.with_file(path, |source_map, file| {
            let (module, diags) = xur::parser::parse_file(file, &mut NodeIdGen::default());
            Inspection {
                text: format!("{module:#?}\n"),
                diagnostics: diagnostics(source_map, &diags),
            }
        })
    }

    /// The bytecode of every function and constant in the root module.
    pub fn bytecode(&self, entry: &str) -> Inspection {
        let entry = normalize(entry);
        let registry = Arc::clone(&self.registry);
        let loaded = self.load_program(&entry, registry);
        let (program, diags) = match loaded {
            Ok(loaded) => loaded,
            Err(error) => return failed_inspection(&entry, &error),
        };
        let diagnostics = diagnostics(&program.krate.source_map, &diags);
        if diags.iter().any(|d| d.level == Level::Error) {
            return Inspection {
                text: String::new(),
                diagnostics,
            };
        }

        let items = ItemIndex::new(&program);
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
        let mut text = String::new();
        for (_, def) in defs {
            if let Some((mut function, _)) = xur::bytecode::lower(&program, &items, def) {
                // The code as the VM runs it.
                xur::bytecode::fold_copies(&mut function);
                text.push_str(&format!(
                    "{}\n",
                    xur::bytecode::display_function(&function, program.resolutions())
                ));
            }
        }
        Inspection { text, diagnostics }
    }

    fn with_file(
        &self,
        path: &str,
        f: impl FnOnce(&SourceMap, &xur::span::SourceFile) -> Inspection,
    ) -> Inspection {
        let path = normalize(path);
        let src = match self.fs.lock().read_to_string(&path) {
            Ok(src) => src,
            Err(error) => return failed_inspection(&path, &error),
        };
        let mut source_map = SourceMap::new();
        let file = source_map.add_file(path, src);
        f(&source_map, &file)
    }
}

fn failed_inspection(path: &str, error: &io::Error) -> Inspection {
    Inspection {
        text: format!("couldn't load `{path}`: {error}\n"),
        diagnostics: Vec::new(),
    }
}
