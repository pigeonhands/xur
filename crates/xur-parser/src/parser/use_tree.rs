//! `use` declarations: the paths after the `use` keyword.
//!
//! A path starts either at a name in scope (`use std::io;`) or at a
//! directory of script files: `::` for the project root, `self::` for the
//! directory of the file being parsed, `super::` (repeatable) for a parent
//! of it. The base is written once, in front of the whole declaration, so
//! it cannot appear inside braces.

use xur_ast::{FileBase, Path, PathSegment, UseBase, UseTree};
use xur_errors::Diag;
use xur_span::{Span, SpecialIdent};

use super::{PResult, Parser};
use crate::token::{Keyword, TokenKind};

/// The identifier that starts a path at a parent directory.
const SUPER: &str = "super";

impl Parser<'_> {
    /// `a::b;` or `a::{b, c::{d, e}};`, after the `use`, as the paths it
    /// imports. Each may be renamed with `as name`.
    pub(super) fn parse_use(&mut self) -> PResult<Vec<UseTree>> {
        let base = self.parse_use_base()?;
        let mut trees = Vec::new();
        // Only a file base can be followed directly by a group: every name
        // in `use ::{a, b};` is a file.
        if matches!(base, UseBase::File { .. }) && self.eat(TokenKind::LBrace) {
            self.nested(|this| {
                this.parse_delimited(TokenKind::RBrace, |this| {
                    this.parse_use_tree(base, &[], &mut trees)
                })
            })?;
        } else {
            self.parse_use_tree(base, &[], &mut trees)?;
        }
        self.expect_semi()?;
        Ok(trees)
    }

    /// The `::`, `self::` or `super::super::` a `use` may start with.
    fn parse_use_base(&mut self) -> PResult<UseBase> {
        let lo = self.token.span;
        let base = match self.token.kind {
            TokenKind::ColonColon => {
                self.bump();
                FileBase::ProjectRoot
            }
            TokenKind::Ident(name)
                if name == SpecialIdent::SelfValue.as_ref()
                    && self.look_ahead(1) == TokenKind::ColonColon =>
            {
                self.bump(); // `self`
                self.bump(); // `::`
                FileBase::ImporterDirectory
            }
            TokenKind::Ident(SUPER) => {
                let mut levels = 0;
                while self.token.kind == TokenKind::Ident(SUPER) {
                    self.bump();
                    self.expect(TokenKind::ColonColon)?;
                    levels += 1;
                }
                FileBase::Parent { levels }
            }
            _ => return Ok(UseBase::Scope),
        };
        Ok(UseBase::File {
            base,
            span: lo.to(self.prev_token.span),
        })
    }

    /// A path after `prefix::`, ending in a name or a braced list of more.
    fn parse_use_tree(
        &mut self,
        base: UseBase,
        prefix: &[PathSegment],
        trees: &mut Vec<UseTree>,
    ) -> PResult<()> {
        if self.token.kind == TokenKind::ColonColon {
            return Err(misplaced_use_base(self.token.span, "`::`"));
        }
        let lo = self.token.span;
        let mut segments = prefix.to_vec();
        loop {
            let ident = self.parse_ident()?;
            if ident.name.as_str() == SUPER {
                return Err(misplaced_use_base(ident.span, "`super::`"));
            }
            if ident.name == SpecialIdent::SelfValue.symbol() {
                if self.token.kind == TokenKind::ColonColon {
                    return Err(misplaced_use_base(ident.span, "`self::`"));
                }
                if segments.is_empty() {
                    return Err(
                        Diag::error("`self` needs a path before it to import", ident.span)
                            .with_label(ident.span, "nothing for `self` to name")
                            .with_note("`use a::{self, b};` imports `a` and `a::b`"),
                    );
                }
                // `path::self` (e.g. the `self` in `use a::b::{self, c}`)
                // imports the prefix path itself, binding its last segment.
                // It is a leaf, so stop here and emit the prefix as the
                // import path.
                break;
            }
            segments.push(PathSegment { ident, args: None });
            if !self.eat(TokenKind::ColonColon) {
                break;
            }
            if self.eat(TokenKind::LBrace) {
                self.nested(|this| {
                    this.parse_delimited(TokenKind::RBrace, |this| {
                        this.parse_use_tree(base, &segments, trees)
                    })
                })?;
                return Ok(());
            }
        }
        let path_span = lo.to(self.prev_token.span);
        let rename = if self.eat_keyword(Keyword::As) {
            Some(self.parse_ident()?)
        } else {
            None
        };
        let path = Path {
            id: self.next_id(),
            segments,
            span: path_span,
        };
        trees.push(UseTree {
            base,
            path,
            rename,
            span: lo.to(self.prev_token.span),
        });
        Ok(())
    }
}

/// The error for a `::`, `self::` or `super::` at `span`, which is not the
/// start of a `use`.
fn misplaced_use_base(span: Span, written: &str) -> Diag {
    Diag::error(
        format!("{written} may only start a `use` declaration"),
        span,
    )
    .with_label(span, "not allowed inside a path or braces")
    .with_note(
        "write `::`, `self::` or `super::` once, right after `use`: \
         `use ::{a, b};` loads the files `a` and `b`",
    )
}
