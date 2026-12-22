//! Signature help: the parameters of the call being written.

use tower_lsp::lsp_types::*;

use crate::hover::{self, FnSignature};
use crate::state::AnalysisState;

/// A call whose arguments are being written.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CallSite {
    /// Where the called name ends, just before the `(`.
    pub callee_end: usize,
    /// The argument being written, from 0.
    pub active_parameter: u32,
}

/// The innermost call whose argument list the end of `before` is in, where
/// `before` is the text of a file up to the cursor. Found from the text
/// alone, so it works while the call is unfinished and does not parse.
pub fn call_site_before(before: &str) -> Option<CallSite> {
    let is_name = |c: char| c.is_alphanumeric() || c == '_';
    let mut closed = 0u32;
    let mut commas = 0;
    let mut in_string = false;
    for (index, c) in before.char_indices().rev() {
        if in_string {
            in_string = c != '"' || before[..index].ends_with('\\');
            continue;
        }
        match c {
            '"' => in_string = true,
            ')' | ']' | '}' => closed += 1,
            '(' | '[' | '{' if closed > 0 => closed -= 1,
            '(' => {
                let callee = before[..index].trim_end();
                if callee.chars().next_back().is_some_and(is_name) {
                    return Some(CallSite {
                        callee_end: callee.len(),
                        active_parameter: commas,
                    });
                }
                // A parenthesised expression or a tuple: one argument of
                // whatever is around it.
                commas = 0;
            }
            '[' => commas = 0,
            // The body of a block or closure is no argument list.
            '{' => return None,
            ',' if closed == 0 => commas += 1,
            ';' if closed == 0 => return None,
            _ => {}
        }
    }
    None
}

/// The signature of the function or method whose name ends at the global
/// `callee_end`, with `active_parameter` marked.
pub fn signature_at(
    state: &AnalysisState,
    callee_end: usize,
    active_parameter: u32,
) -> Option<SignatureHelp> {
    let signature = callee_signature(state, callee_end)?;
    let parameters = signature
        .params
        .iter()
        .map(|parameter| ParameterInformation {
            label: ParameterLabel::Simple(parameter.clone()),
            documentation: None,
        });
    Some(SignatureHelp {
        signatures: vec![SignatureInformation {
            label: signature.label(),
            documentation: None,
            parameters: Some(parameters.collect()),
            active_parameter: Some(active_parameter),
        }],
        active_signature: Some(0),
        active_parameter: Some(active_parameter),
    })
}

fn callee_signature(state: &AnalysisState, callee_end: usize) -> Option<FnSignature> {
    let program = &state.program;
    if let Some(method) = hover::method_at(state, callee_end.checked_sub(1)?) {
        return Some(method);
    }
    let resolutions = program.resolutions();
    let name = resolutions.name_at(callee_end)?;
    let res = resolutions.resolution_of(name.id)?;
    hover::fn_signature(res, resolutions, &state.items, &state.registry)
}
