//! Turning literal tokens into values, like rustc's `LitKind::from_token_lit`.
//!
//! A literal that fails to decode is reported here and becomes
//! [`LitKind::Err`], so parsing carries on as if it were valid.

use std::borrow::Cow;
use std::num::IntErrorKind;

use xur_ast::{Lit, LitKind};
use xur_errors::Diag;
use xur_span::{Span, Symbol};

use super::expected::Expected;
use super::{PResult, Parser};
use crate::token::{Keyword, TokenKind};
use crate::unescape::{unescape_bytes, unescape_str};

impl Parser<'_> {
    pub fn parse_lit(&mut self) -> PResult<Lit> {
        match self.parse_opt_signed_lit() {
            Some(lit) => Ok(lit),
            None => {
                self.expected(Expected::Lit);
                Err(self.unexpected())
            }
        }
    }

    /// Parses a literal if the current token is one.
    pub(super) fn parse_opt_lit(&mut self) -> Option<Lit> {
        let span = self.token.span;
        let kind = match self.token.kind {
            TokenKind::IntLit(text) => self.decode_int(text, span),
            TokenKind::FloatLit(text) => LitKind::Float(Symbol::intern(&without_separators(text))),
            TokenKind::StringLit(text) => self.decode_str(text, span),
            TokenKind::ByteStrLit(text) => self.decode_bytes(text, span),
            TokenKind::Keyword(Keyword::True) => LitKind::Bool(true),
            TokenKind::Keyword(Keyword::False) => LitKind::Bool(false),
            _ => return None,
        };
        self.bump();
        Some(Lit { kind, span })
    }

    /// Like [`Self::parse_opt_lit`], also accepting a number with a `-` in
    /// front: where no expression is parsed (patterns, attribute values) the
    /// sign can only belong to the literal.
    pub(super) fn parse_opt_signed_lit(&mut self) -> Option<Lit> {
        let negative = self.token.kind == TokenKind::Minus
            && matches!(
                self.look_ahead(1),
                TokenKind::IntLit(_) | TokenKind::FloatLit(_)
            );
        if !negative {
            return self.parse_opt_lit();
        }
        let minus = self.token.span;
        self.bump();
        let lit = self.parse_opt_lit()?;
        Some(self.negate_lit(lit, minus))
    }

    /// The literal `-lit`, for the number `lit` with a `-` at `minus` in
    /// front of it.
    pub(super) fn negate_lit(&mut self, lit: Lit, minus: Span) -> Lit {
        let span = minus.to(lit.span);
        let kind = match lit.kind {
            LitKind::Int(value) if -value >= LitKind::INT_MIN => LitKind::Int(-value),
            LitKind::Int(_) => {
                self.report(
                    Diag::error("integer literal is too small", span)
                        .with_label(span, "does not fit in 64 bits"),
                );
                LitKind::Err
            }
            LitKind::Float(digits) => LitKind::Float(Symbol::intern(&format!("-{digits}"))),
            other => other,
        };
        Lit { kind, span }
    }

    /// Decodes a decimal, hex (`0x`), octal (`0o`) or binary (`0b`) integer.
    fn decode_int(&mut self, text: &str, span: Span) -> LitKind {
        let digits = without_separators(text);
        let (radix, digits) = match digits.get(..2) {
            Some("0x") => (16, &digits[2..]),
            Some("0o") => (8, &digits[2..]),
            Some("0b") => (2, &digits[2..]),
            _ => (10, &digits[..]),
        };
        let error = match u64::from_str_radix(digits, radix) {
            Ok(value) => return LitKind::Int(i128::from(value)),
            Err(error) => error,
        };
        let (message, label) = match error.kind() {
            IntErrorKind::Empty => (
                "missing digits after the integer base prefix",
                "expected digits".to_owned(),
            ),
            IntErrorKind::InvalidDigit => (
                "invalid digit in integer literal",
                format!("not a base {radix} digit"),
            ),
            _ => (
                "integer literal is too large",
                "does not fit in 64 bits".to_owned(),
            ),
        };
        self.report(Diag::error(message, span).with_label(span, label));
        LitKind::Err
    }

    /// Decodes the contents of a byte string literal token spanning `span`,
    /// reporting every invalid escape.
    fn decode_bytes(&mut self, contents: &str, span: Span) -> LitKind {
        let contents_start = span.start + 2; // skip the `b"`
        let mut value = Vec::with_capacity(contents.len());
        let mut valid = true;
        unescape_bytes(contents, |range, result| match result {
            Ok(byte) => value.push(byte),
            Err(error) => {
                valid = false;
                let span = Span::new(contents_start + range.start, contents_start + range.end);
                self.diags
                    .push(Diag::error(error.to_string(), span).with_label(span, error.label()));
            }
        });
        if valid {
            LitKind::ByteStr(value.into())
        } else {
            LitKind::Err
        }
    }

    /// Decodes the contents of a string literal token spanning `span`,
    /// reporting every invalid escape.
    fn decode_str(&mut self, contents: &str, span: Span) -> LitKind {
        let contents_start = span.start + 1; // skip the opening quote
        let mut value = String::with_capacity(contents.len());
        let mut valid = true;
        unescape_str(contents, |range, result| match result {
            Ok(c) => value.push(c),
            Err(error) => {
                valid = false;
                let span = Span::new(contents_start + range.start, contents_start + range.end);
                self.diags
                    .push(Diag::error(error.to_string(), span).with_label(span, error.label()));
            }
        });
        if valid {
            LitKind::Str(Symbol::intern(&value))
        } else {
            LitKind::Err
        }
    }
}

/// A number's text without its `_` separators; borrowed when it has none.
fn without_separators(text: &str) -> Cow<'_, str> {
    if text.contains('_') {
        Cow::Owned(text.replace('_', ""))
    } else {
        Cow::Borrowed(text)
    }
}
