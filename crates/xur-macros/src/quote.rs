//! Implementation of the [`xur_quote!`](crate::xur_quote) macro.

use proc_macro2::{Delimiter, Ident, Span, TokenStream, TokenTree};
use quote::{quote, quote_spanned};

/// Expands a `xur_quote!` body into a Rust block that builds the xur source
/// `String` at runtime.
pub(crate) fn expand(input: TokenStream) -> TokenStream {
    let ops = match build(input) {
        Ok(ops) => ops,
        Err((span, msg)) => return compile_error(span, &msg),
    };

    // Each op appends to the output string; a single space between ops guarantees
    // no two adjacent tokens merge (e.g. `fn`+`#name`). xur ignores extra spaces.
    let mut body = TokenStream::new();
    for (i, op) in ops.iter().enumerate() {
        if i > 0 {
            body.extend(quote! { __xur_quote_out.push(' '); });
        }
        match op {
            Op::Lit(s) => body.extend(quote! { __xur_quote_out.push_str(#s); }),
            Op::Interp(id) => {
                body.extend(quote! { ToXur::to_xur(&#id, &mut __xur_quote_out); });
            }
        }
    }

    quote! {{
        let mut __xur_quote_out = ::std::string::String::new();
        #body
        __xur_quote_out
    }}
}

/// A piece of the template: either pre-rendered literal xur text, or a runtime
/// interpolation of a binding named by `ident`.
enum Op {
    Lit(String),
    Interp(Ident),
}

/// Walks a token stream into ordered [`Op`]s. Runs of literal tokens are rendered
/// with `proc_macro2`'s round-tripping `to_string`; only groups that actually
/// contain a `#` are descended into (everything else stringifies wholesale).
fn build(stream: TokenStream) -> Result<Vec<Op>, (Span, String)> {
    let mut ops = Vec::new();
    let mut pending: Vec<TokenTree> = Vec::new();
    let mut iter = stream.into_iter().peekable();

    while let Some(tt) = iter.next() {
        match &tt {
            TokenTree::Punct(p) if p.as_char() == '#' => match iter.peek() {
                Some(TokenTree::Ident(_)) => {
                    flush(&mut ops, &mut pending);
                    let Some(TokenTree::Ident(id)) = iter.next() else {
                        unreachable!("peeked an ident")
                    };
                    ops.push(Op::Interp(id));
                }
                _ => {
                    return Err((
                        p.span(),
                        "`#` must be followed by an identifier to interpolate".to_owned(),
                    ));
                }
            },
            TokenTree::Group(g) if has_hash(&g.stream()) => {
                flush(&mut ops, &mut pending);
                let (open, close) = delims(g.delimiter());
                if !open.is_empty() {
                    ops.push(Op::Lit(open.to_owned()));
                }
                ops.extend(build(g.stream())?);
                if !close.is_empty() {
                    ops.push(Op::Lit(close.to_owned()));
                }
            }
            // A plain token, or a group with no interpolation inside: accumulate and
            // let `to_string` render it (and its delimiters) in one go.
            _ => pending.push(tt),
        }
    }
    flush(&mut ops, &mut pending);
    Ok(ops)
}

/// Flushes accumulated literal tokens into a single rendered [`Op::Lit`].
fn flush(ops: &mut Vec<Op>, pending: &mut Vec<TokenTree>) {
    if pending.is_empty() {
        return;
    }
    let ts: TokenStream = std::mem::take(pending).into_iter().collect();
    ops.push(Op::Lit(ts.to_string()));
}

/// Whether a `#` appears anywhere in `stream` (at any nesting depth).
fn has_hash(stream: &TokenStream) -> bool {
    stream.clone().into_iter().any(|tt| match tt {
        TokenTree::Punct(p) => p.as_char() == '#',
        TokenTree::Group(g) => has_hash(&g.stream()),
        _ => false,
    })
}

fn delims(d: Delimiter) -> (&'static str, &'static str) {
    match d {
        Delimiter::Parenthesis => ("(", ")"),
        Delimiter::Brace => ("{", "}"),
        Delimiter::Bracket => ("[", "]"),
        Delimiter::None => ("", ""),
    }
}

fn compile_error(span: Span, msg: &str) -> TokenStream {
    quote_spanned! { span => compile_error!(#msg); }
}
