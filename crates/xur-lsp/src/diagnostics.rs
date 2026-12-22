//! Compiler diagnostics as LSP diagnostics.

use std::collections::HashMap;

use tower_lsp::lsp_types::*;
use xur_errors::{Diag, Level};

use crate::state::AnalysisState;

/// `diags`, found in the program of `state`, by the file each is in.
pub fn group_diagnostics(state: &AnalysisState, diags: &[Diag]) -> HashMap<Url, Vec<Diagnostic>> {
    let mut grouped: HashMap<Url, Vec<Diagnostic>> = HashMap::new();
    for diag in diags {
        let location = state.location(diag.span);
        let severity = match diag.level {
            Level::Error => DiagnosticSeverity::ERROR,
            Level::Warning => DiagnosticSeverity::WARNING,
        };
        let related: Vec<DiagnosticRelatedInformation> = diag
            .labels
            .iter()
            .map(|label| DiagnosticRelatedInformation {
                location: state.location(label.span),
                message: label.message.clone(),
            })
            .collect();
        let mut message = diag.message.clone();
        for note in &diag.notes {
            message.push_str("\nnote: ");
            message.push_str(note);
        }
        grouped.entry(location.uri).or_default().push(Diagnostic {
            range: location.range,
            severity: Some(severity),
            message,
            related_information: if related.is_empty() {
                None
            } else {
                Some(related)
            },
            ..Default::default()
        });
    }
    grouped
}
