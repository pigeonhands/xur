//! Implementation of the [`xur_quote!`](crate::xur_quote) macro.

use proc_macro2::{Delimiter, Ident, Span, TokenStream, TokenTree};
use quote::{quote, quote_spanned};

/// Expands a `xur_quote!` body into a Rust block that builds the xur source
/// `String` at runtime.
pub(crate) fn expand(input: TokenStream) -> TokenStream {
    let ops = match check_literals(&input).and_then(|()| build(input)) {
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
                // `#` is also xur syntax: `#[attribute]`, `#![attribute]`
                // and the map literal `#{ .. }`. It is passed through, and
                // what follows is handled as any other token.
                Some(TokenTree::Group(g))
                    if matches!(g.delimiter(), Delimiter::Bracket | Delimiter::Brace) =>
                {
                    pending.push(tt);
                }
                // `#![` is written without spaces: at the start of a file
                // that is what tells an attribute from a `#!` shebang line.
                Some(TokenTree::Punct(next)) if next.as_char() == '!' => {
                    iter.next();
                    match iter.next() {
                        Some(TokenTree::Group(g)) if g.delimiter() == Delimiter::Bracket => {
                            flush(&mut ops, &mut pending);
                            ops.push(Op::Lit("#![".to_owned()));
                            ops.extend(build(g.stream())?);
                            ops.push(Op::Lit("]".to_owned()));
                        }
                        _ => {
                            return Err((
                                p.span(),
                                "`#!` must begin an attribute, `#![..]`".to_owned(),
                            ));
                        }
                    }
                }
                _ => {
                    return Err((
                        p.span(),
                        "`#` must be followed by an identifier to interpolate, \
                         or begin `#[..]`, `#![..]` or `#{..}`"
                            .to_owned(),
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

/// Rejects the tokens Rust lexes that are not xur: they would be written
/// into the generated source as they are and fail to parse there, far from
/// the template that holds them.
fn check_literals(stream: &TokenStream) -> Result<(), (Span, String)> {
    for tt in stream.clone() {
        match tt {
            TokenTree::Group(g) => check_literals(&g.stream())?,
            TokenTree::Literal(lit) => {
                if let Some(problem) = rust_only_literal(&lit.to_string()) {
                    return Err((lit.span(), format!("xur has no {problem}")));
                }
            }
            TokenTree::Punct(p) if p.as_char() == '\'' => {
                return Err((p.span(), "xur has no lifetimes or labels".to_owned()));
            }
            TokenTree::Punct(_) | TokenTree::Ident(_) => {}
        }
    }
    Ok(())
}

/// What kind of literal `text` is, if it is one Rust has and xur does not.
fn rust_only_literal(text: &str) -> Option<&'static str> {
    const INT_SUFFIXES: [&str; 12] = [
        "i8", "i16", "i32", "i64", "i128", "isize", "u8", "u16", "u32", "u64", "u128", "usize",
    ];
    let first = text.chars().next()?;
    if first.is_ascii_digit() {
        let radix_prefixed = ["0x", "0o", "0b"].iter().any(|p| text.starts_with(p));
        if INT_SUFFIXES.iter().any(|suffix| text.ends_with(suffix)) {
            return Some("integer type suffixes; write the plain number, or cast it with `as`");
        }
        // In `0x1f32` the `f32` is digits.
        if !radix_prefixed && (text.ends_with("f32") || text.ends_with("f64")) {
            return Some("float type suffixes; write the plain number");
        }
        return None;
    }
    match text {
        _ if text.starts_with('\'') || text.starts_with("b'") => {
            Some("character literals; use a one-character string")
        }
        _ if text.starts_with("r\"") || text.starts_with("r#") => {
            Some("raw strings; use an escaped string, or interpolate a `Str`")
        }
        _ if text.starts_with("br") => Some("raw byte strings; use an escaped `b\"..\"`"),
        _ if text.starts_with('c') => Some("C string literals"),
        _ => None,
    }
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

#[cfg(test)]
mod tests {
    use super::*;

    /// The error a template is rejected with, if it is.
    fn rejection(template: &str) -> Option<String> {
        let stream: TokenStream = template.parse().expect("the template lexes as Rust");
        check_literals(&stream)
            .and_then(|()| build(stream).map(drop))
            .err()
            .map(|(_, message)| message)
    }

    #[test]
    fn literals_only_rust_has_are_rejected() {
        for (template, problem) in [
            ("let a = 1u8;", "integer type suffixes"),
            ("f(0xffusize)", "integer type suffixes"),
            ("let a = 1.5f32;", "float type suffixes"),
            ("let a = 2f64;", "float type suffixes"),
            ("let c = 'x';", "character literals"),
            ("let c = b'x';", "character literals"),
            ("{ [r\"raw\"] }", "raw strings"),
            ("let s = r#\"raw\"#;", "raw strings"),
            ("let s = br\"raw\";", "raw byte strings"),
            ("let s = c\"text\";", "C string literals"),
            ("fn f<'a>() {}", "lifetimes"),
        ] {
            let message = rejection(template).unwrap_or_else(|| panic!("{template} passed"));
            assert!(message.contains(problem), "{template}: {message}");
        }
    }

    #[test]
    fn literals_xur_has_pass() {
        for template in [
            "let a = [1, 0x1f32, 0b101, 1_000, 2.5, 1e9, 0xf64];",
            "let s = \"text\\n\"; let b = b\"bytes\";",
            "let t = true;",
        ] {
            assert_eq!(rejection(template), None, "{template}");
        }
    }

    #[test]
    fn a_hash_must_interpolate_or_begin_xur_syntax() {
        assert_eq!(
            rejection("#[repr(u8)] enum E { A } #![disable_jit] #{ k: #v }"),
            None
        );
        assert!(rejection("a # 1").unwrap().contains("must be followed by"));
        assert!(
            rejection("a # (b)")
                .unwrap()
                .contains("must be followed by")
        );
    }

    #[test]
    fn a_hash_and_bang_must_begin_an_attribute() {
        let message = rejection("#!{}").unwrap();
        assert!(message.contains("must begin an attribute"), "{message}");
    }
}
