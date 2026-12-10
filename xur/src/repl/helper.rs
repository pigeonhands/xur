//! The `rustyline` helper: Tab-completion of identifiers that are in scope.
//! Hinting, highlighting and validation use the default (no-op) behaviour;
//! multi-line continuation is handled by the read loop in [`super`].

use rustyline::completion::{Completer, Pair};
use rustyline::highlight::Highlighter;
use rustyline::hint::Hinter;
use rustyline::validate::Validator;
use rustyline::{Context, Helper};

/// Completes the identifier under the cursor against the names currently in
/// REPL scope, refreshed after each entry.
#[derive(Default)]
pub struct ReplHelper {
    names: Vec<String>,
}

impl ReplHelper {
    pub fn set_names(&mut self, names: Vec<String>) {
        self.names = names;
    }
}

impl Completer for ReplHelper {
    type Candidate = Pair;

    fn complete(
        &self,
        line: &str,
        pos: usize,
        _ctx: &Context<'_>,
    ) -> rustyline::Result<(usize, Vec<Pair>)> {
        // The identifier word being typed ends at `pos`; find its start.
        let start = line[..pos]
            .rfind(|c: char| !(c.is_alphanumeric() || c == '_'))
            .map_or(0, |i| i + 1);
        let prefix = &line[start..pos];
        if prefix.is_empty() {
            return Ok((start, Vec::new()));
        }
        let candidates = self
            .names
            .iter()
            .filter(|name| name.starts_with(prefix))
            .map(|name| Pair {
                display: name.clone(),
                replacement: name.clone(),
            })
            .collect();
        Ok((start, candidates))
    }
}

impl Hinter for ReplHelper {
    type Hint = String;
}
impl Highlighter for ReplHelper {}
impl Validator for ReplHelper {}
impl Helper for ReplHelper {}
