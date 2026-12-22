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
            .char_indices()
            .rfind(|(_, c)| !(c.is_alphanumeric() || *c == '_'))
            .map_or(0, |(index, c)| index + c.len_utf8());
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

#[cfg(test)]
mod tests {
    use rustyline::history::DefaultHistory;

    use super::*;

    fn complete(names: &[&str], line: &str) -> (usize, Vec<String>) {
        let mut helper = ReplHelper::default();
        helper.set_names(names.iter().map(|name| (*name).to_owned()).collect());
        let history = DefaultHistory::new();
        let (start, candidates) = helper
            .complete(line, line.len(), &Context::new(&history))
            .unwrap();
        let names = candidates.into_iter().map(|pair| pair.replacement);
        (start, names.collect())
    }

    #[test]
    fn completes_the_word_before_the_cursor() {
        let names = ["print", "println", "parse"];
        assert_eq!(
            complete(&names, "x = pri"),
            (4, vec!["print".to_owned(), "println".to_owned()])
        );
        assert_eq!(complete(&names, "x = "), (4, Vec::new()));
    }

    #[test]
    fn completes_after_a_character_of_several_bytes() {
        let names = ["print", "parse"];
        // The arrow takes three bytes, the quote one.
        assert_eq!(
            complete(&names, "\"→\" + pa"),
            (8, vec!["parse".to_owned()])
        );
        assert_eq!(complete(&names, "→pr"), (3, vec!["print".to_owned()]));
    }
}
