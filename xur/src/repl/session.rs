//! The REPL evaluation core: turn one complete input into module source,
//! ingest + resolve it, evaluate the entry, and print the result or the
//! diagnostics. Kept separate from the line-editing loop so it can be tested
//! headlessly.

use std::collections::HashMap;
use std::io::{self, Write};
use std::path::PathBuf;
use std::sync::Arc;

use anyhow::{Result, anyhow};
use xur_resolve::Program;
use xur_runtime::{RuntimeError, Value};
use xur_span::OverlayFileLoader;
use xur_vm::Vm;

use crate::diagnostics;

/// What a line of input is, which decides how it's wrapped into module items
/// (a module has no top-level statements, so everything becomes an item).
enum Kind {
    /// A definition (`fn`/`struct`/`enum`/`const`/`use`/`impl`/…): emitted
    /// verbatim and promoted so later lines see it.
    Item,
    /// `let x = e`: rewritten to `const x = e` so the binding persists, then
    /// its value is shown.
    Let,
    /// Anything else: wrapped in `const __replN = { .. }`, evaluated, and shown
    /// (a trailing `;` makes the block `Unit`, suppressing output — as usual).
    Expr,
}

fn classify(input: &str) -> Kind {
    // Only items take attributes.
    if input.trim_start().starts_with("#[") {
        return Kind::Item;
    }
    match input.split_whitespace().next() {
        Some(
            "fn" | "struct" | "enum" | "const" | "use" | "impl" | "type" | "trait" | "mod" | "pub",
        ) => Kind::Item,
        Some("let") => Kind::Let,
        _ => Kind::Expr,
    }
}

/// `let x = e` / `let x: T = e` → the binding name and `const x = e;`. `None`
/// if the shape isn't a simple named binding (e.g. a destructuring pattern),
/// which the caller then lets fail as an ordinary diagnostic.
fn rewrite_let(input: &str) -> Option<(String, String)> {
    let rest = input.trim().strip_prefix("let")?.trim_start();
    let name_end = rest.find(|c: char| c == ':' || c == '=' || c.is_whitespace())?;
    let name = rest[..name_end].trim();
    // Only a simple identifier binding becomes a persistent `const`; a
    // destructuring pattern (`let (a, b) = ..`) isn't one, so fall through.
    let is_ident = !name.is_empty()
        && name.chars().enumerate().all(|(i, c)| {
            c == '_'
                || if i == 0 {
                    c.is_ascii_alphabetic()
                } else {
                    c.is_ascii_alphanumeric()
                }
        });
    if !is_ident {
        return None;
    }
    let mut wrapped = format!("const {rest}");
    if !wrapped.trim_end().ends_with(';') {
        wrapped.push(';');
    }
    Some((name.to_string(), wrapped))
}

/// One REPL session: an incrementally-grown program plus a counter for naming
/// each entry's synthetic module and expression binding.
pub struct Session {
    vm: Vm,
    counter: usize,
}

impl Session {
    /// A fresh session over an empty root module, with the full standard
    /// library. Real `std::import`/paths still resolve (the loader falls back
    /// to disk).
    pub fn new() -> Result<Self> {
        let registry = Arc::new(xur_std::registry());
        let natives = Box::new(Arc::clone(&registry));
        let root = PathBuf::from("<repl>");
        let mut overrides = HashMap::new();
        overrides.insert(root.clone(), String::new());
        let loader = Box::new(OverlayFileLoader::new(overrides));
        let (program, diags) = Program::load(&root, loader, natives, Some(xur_std::PRELUDE))
            .map_err(|e| anyhow!("failed to start the REPL: {e}"))?;
        if !diags.is_empty() {
            let messages: Vec<_> = diags.iter().map(|d| d.message.clone()).collect();
            return Err(anyhow!("prelude failed to load: {}", messages.join("; ")));
        }
        let vm = Vm::new(program, registry, Box::new(io::stdout()));
        Ok(Self { vm, counter: 0 })
    }

    /// Clears all definitions by starting a new empty session.
    pub fn reset(&mut self) -> Result<()> {
        *self = Self::new()?;
        Ok(())
    }

    /// Names in scope at the prompt, for tab-completion.
    pub fn completions(&self) -> Vec<String> {
        self.vm.completions()
    }

    /// Evaluates one complete input, printing its value or any diagnostics.
    /// Never returns an error: a bad line is reported and the session lives on.
    pub fn eval(&mut self, input: &str) {
        let input = input.trim();
        if input.is_empty() {
            return;
        }
        self.counter += 1;
        let n = self.counter;
        let name = format!("<repl:{n}>");

        // (source, entry-to-evaluate, whether to promote into later scope)
        let (src, entry, promote) = match classify(input) {
            Kind::Item => (input.to_string(), None, true),
            Kind::Let => match rewrite_let(input) {
                Some((binding, wrapped)) => (wrapped, Some(binding), true),
                // Not a simple binding: let it run as an expression and fail
                // with a real diagnostic rather than guessing.
                None => fallback_expr(input, n),
            },
            Kind::Expr => fallback_expr(input, n),
        };

        // Ctrl-C stops what the line runs and comes back to the prompt.
        let interrupt = self.vm.interrupt_handle();
        let _interruptible = crate::interrupt::stops(interrupt.clone());
        self.eval_source(&name, &src, entry, promote);
        if interrupt.is_interrupted() {
            interrupt.clear();
        }
        // What the line printed is shown before the next prompt.
        self.vm.flush_stdout();
        let _ = io::stdout().flush();
    }

    /// Ingests `src` as the module `name` and shows the value of `entry`,
    /// if the line has one.
    fn eval_source(&mut self, name: &str, src: &str, entry: Option<String>, promote: bool) {
        let (module, diags) = self.vm.ingest(name, src);
        if !diags.is_empty() {
            self.render_diags(diags);
            return;
        }
        if promote {
            self.vm.promote(module);
        }
        let Some(entry) = entry else {
            return; // a definition: nothing to print
        };
        let Some(def) = self.vm.module_value(module, &entry) else {
            return;
        };
        // A binding is remembered, for the lines that name it later; the
        // value of a line that is only shown is not.
        let value = if promote {
            self.vm.eval_def(def)
        } else {
            self.vm.eval_entry(def)
        };
        match value {
            Ok(value) if !matches!(value, Value::Unit) => {
                println!("{}", self.vm.display(&value));
            }
            Ok(_) => {}
            Err(error) => self.render_error(error),
        }
    }

    fn render_diags(&self, diags: Vec<xur_errors::Diag>) {
        let program = self.vm.program();
        let _ = diagnostics::emit(&program.krate.source_map, diags);
    }

    fn render_error(&self, error: RuntimeError) {
        let program = self.vm.program();
        let source_map = &program.krate.source_map;
        match error.span() {
            Some(span) => {
                let _ = diagnostics::emit(source_map, [error.into_diag(span)]);
            }
            None => {
                eprintln!("error: {}", error.message());
                for note in error.notes() {
                    eprintln!("  {note}");
                }
            }
        }
    }
}

/// Wrap a bare expression / statement line as an evaluable constant. A block
/// body lets the line be an expression or a statement; a trailing `;` yields
/// `Unit` and so prints nothing.
fn fallback_expr(input: &str, n: usize) -> (String, Option<String>, bool) {
    let entry = format!("__repl{n}");
    (
        // The line may end in a `//` comment, which must not reach the
        // closing brace.
        format!("const {entry} = {{ {input}\n}};"),
        Some(entry),
        false,
    )
}

#[cfg(test)]
mod tests {
    use super::{Kind, classify, rewrite_let};

    fn kind(input: &str) -> &'static str {
        match classify(input) {
            Kind::Item => "item",
            Kind::Let => "let",
            Kind::Expr => "expr",
        }
    }

    #[test]
    fn classifies_items_lets_and_expressions() {
        assert_eq!(kind("fn main() {}"), "item");
        assert_eq!(kind("struct P { a: i64 }"), "item");
        assert_eq!(kind("pub fn f() {}"), "item");
        assert_eq!(kind("const K = 1"), "item");
        assert_eq!(kind("#[repr(u8)] enum E { A = 1 }"), "item");
        assert_eq!(kind("let x = 5"), "let");
        // Not an item keyword — just a call/ident that starts similarly.
        assert_eq!(kind("foo()"), "expr");
        assert_eq!(kind("structure"), "expr");
        assert_eq!(kind("x + 1"), "expr");
        assert_eq!(kind("if c { 1 } else { 2 }"), "expr");
    }

    #[test]
    fn rewrites_let_to_const() {
        assert_eq!(
            rewrite_let("let x = 5"),
            Some(("x".to_string(), "const x = 5;".to_string()))
        );
        assert_eq!(
            rewrite_let("let y: i64 = 5;"),
            Some(("y".to_string(), "const y: i64 = 5;".to_string()))
        );
        assert_eq!(
            rewrite_let("let z=f(1)"),
            Some(("z".to_string(), "const z=f(1);".to_string()))
        );
        // A destructuring binding has no single name: left to fail as a diag.
        assert_eq!(rewrite_let("let (a, b) = pair"), None);
    }
}
