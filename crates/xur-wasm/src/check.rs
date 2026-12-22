//! Type-checking a program without running it.

use std::sync::Arc;

use xur::bytecode::ItemIndex;
use xur::errors::Level;
use xur::types::Options;

use crate::session::{Diagnostic, Session, diagnostics};

impl Session {
    /// Everything wrong with the program rooted at `entry`, found without
    /// running it: what loading and resolving it reports, and if it
    /// resolves, its type errors and the mistakes only found when its code
    /// is lowered to bytecode (a struct literal missing a field, `break`
    /// outside a loop). Empty for a program with nothing wrong.
    ///
    /// With `strict`, also what is suspicious rather than sure to fail: a
    /// variable without a written type given a value of another type than
    /// its first, and branches or list elements of different types.
    pub fn check(&self, entry: &str, strict: bool) -> Vec<Diagnostic> {
        let entry = crate::vfs::normalize(entry);
        let registry = Arc::clone(self_registry(self));
        let (program, load_diags) = match self.load_program(&entry, Arc::clone(&registry)) {
            Ok(loaded) => loaded,
            Err(error) => {
                let message = format!("couldn't load `{entry}`: {error}");
                return vec![Diagnostic {
                    level: Level::Error.to_string(),
                    rendered: format!("{message}\n"),
                    message,
                    file: None,
                    from: 0,
                    to: 0,
                }];
            }
        };
        let source_map = &program.krate.source_map;
        if load_diags.iter().any(|diag| diag.level == Level::Error) {
            return diagnostics(source_map, &load_diags);
        }
        let items = ItemIndex::new(&program);
        let mut found = load_diags;
        let type_errors =
            xur::types::check_program_with(&program, &items, &registry, Options { strict })
                .diagnostics(&program, &registry, Level::Error);
        // Lowering finds some of the same mistakes: each place once.
        let lowered = xur::bytecode::lower_program(&program, &items).diags;
        found.extend(lowered.into_iter().filter(|diag| {
            type_errors
                .iter()
                .all(|other| diag.span.end <= other.span.start || other.span.end <= diag.span.start)
        }));
        found.extend(type_errors);
        found.sort_by_key(|diag| (diag.span.start, diag.span.end));
        diagnostics(source_map, &found)
    }
}

/// The session's registry as the shared handle programs are loaded with.
fn self_registry(session: &Session) -> &Arc<xur::runtime::Registry> {
    session.shared_registry()
}
