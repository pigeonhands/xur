//! Compiler diagnostics as LSP diagnostics.

use std::collections::HashMap;

use tower_lsp::lsp_types::*;
use xur_errors::{Diag, Level};
use xur_span::SourceMap;

use crate::util::span_to_range;

pub fn group_diagnostics(sm: &SourceMap, diags: &[Diag]) -> HashMap<Url, Vec<Diagnostic>> {
    let mut grouped: HashMap<Url, Vec<Diagnostic>> = HashMap::new();
    for diag in diags {
        let (uri, range) = span_to_range(sm, diag.span);
        let severity = match diag.level {
            Level::Error => DiagnosticSeverity::ERROR,
            Level::Warning => DiagnosticSeverity::WARNING,
        };
        let related: Vec<DiagnosticRelatedInformation> = diag
            .labels
            .iter()
            .map(|label| {
                let (label_uri, label_range) = span_to_range(sm, label.span);
                DiagnosticRelatedInformation {
                    location: Location::new(label_uri, label_range),
                    message: label.message.clone(),
                }
            })
            .collect();
        let mut message = diag.message.clone();
        for note in &diag.notes {
            message.push_str("\nnote: ");
            message.push_str(note);
        }
        grouped.entry(uri).or_default().push(Diagnostic {
            range,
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
