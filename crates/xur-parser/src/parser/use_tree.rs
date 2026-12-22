//! `use` declarations: the paths after the `use` keyword.

use xur_ast::{Path, PathSegment, UseTree};
use xur_span::SpecialIdent;

use super::{PResult, Parser};
use crate::token::TokenKind;

impl Parser<'_> {
    /// `a::b;` or `a::{b, c::{d, e}};`, after the `use`, as the paths it
    /// imports.
    pub(super) fn parse_use(&mut self) -> PResult<Vec<UseTree>> {
        let mut trees = Vec::new();
        self.parse_use_tree(&[], &mut trees)?;
        self.expect_semi()?;
        Ok(trees)
    }

    /// A path after `prefix::`, ending in a name or a braced list of more.
    fn parse_use_tree(&mut self, prefix: &[PathSegment], trees: &mut Vec<UseTree>) -> PResult<()> {
        let lo = self.token.span;
        let mut segments = prefix.to_vec();
        loop {
            let ident = self.parse_ident()?;
            // `path::self` (e.g. the `self` in `use a::b::{self, c}`) imports the
            // prefix path itself, binding its last segment. It is a leaf, so stop
            // here and emit the prefix as the import path.
            if ident.name == SpecialIdent::SelfValue.symbol() && !segments.is_empty() {
                break;
            }
            segments.push(PathSegment { ident, args: None });
            if !self.eat(TokenKind::ColonColon) {
                break;
            }
            if self.eat(TokenKind::LBrace) {
                self.nested(|this| {
                    this.parse_delimited(TokenKind::RBrace, |this| {
                        this.parse_use_tree(&segments, trees)
                    })
                })?;
                return Ok(());
            }
        }
        let span = lo.to(self.prev_token.span);
        let path = Path {
            id: self.next_id(),
            segments,
            span,
        };
        trees.push(UseTree { path, span });
        Ok(())
    }
}
