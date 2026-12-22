//! Items, attributes and whole source files, with item-level error recovery.

use xur_ast::{
    Attribute, ConstItem, EnumDef, FieldDef, Fn, FnDecl, FnRetTy, GenericParam, Generics, Impl,
    Item, ItemKind, MetaItem, MetaItemInner, MetaItemKind, Module, Param, Path, PathSegment, Ty,
    TyKind, UseTree, Variant, VariantData, Visibility,
};
use xur_errors::Diag;
use xur_span::{Ident, Span, SpecialIdent};

use super::expected::Expected;
use super::{PResult, Parser, PathStyle};
use crate::token::{Keyword, TokenKind};

impl Parser<'_> {
    /// Parses a whole source file. An item that fails to parse is reported
    /// and skipped, so every broken item in the file is reported in one pass.
    pub fn parse_module(&mut self) -> Module {
        // Inner (module-level) attributes, `#![name]`, come first, before any
        // item. A parse error here is reported but does not abort the file.
        let attrs = self.parse_inner_attrs().unwrap_or_else(|diag| {
            self.report(diag);
            Vec::new()
        });
        let mut items = Vec::new();
        while !self.is_at_end() {
            let start = self.pos;
            match self.parse_item() {
                Ok(item) => items.push(item),
                Err(diag) => {
                    self.report(diag);
                    self.recover_item();
                    if self.pos == start {
                        self.bump(); // always make progress
                    }
                }
            }
        }
        Module {
            attrs,
            items,
            span: Span::new(self.offset, self.offset + self.src.len()),
        }
    }

    /// Whether the current token can start an item.
    pub(super) fn is_item_start(&self) -> bool {
        // `#[` starts an attribute; `#{` is a map literal, an expression.
        let attribute =
            self.token.kind == TokenKind::Hash && self.look_ahead(1) == TokenKind::LBracket;
        attribute
            || matches!(
                self.token.kind,
                TokenKind::Keyword(
                    Keyword::Pub
                        | Keyword::Use
                        | Keyword::Const
                        | Keyword::Fn
                        | Keyword::Struct
                        | Keyword::Enum
                        | Keyword::Impl
                )
            )
    }

    pub fn parse_item(&mut self) -> PResult<Item> {
        let lo = self.token.span;
        let attrs = self.parse_outer_attrs()?;
        let vis = self.parse_vis();
        let kind = match self.token.kind {
            TokenKind::Keyword(Keyword::Use) => {
                self.bump();
                ItemKind::Use(self.parse_use()?)
            }
            TokenKind::Keyword(Keyword::Const) => {
                self.bump();
                ItemKind::Const(Box::new(self.parse_const()?))
            }
            TokenKind::Keyword(Keyword::Fn) => {
                self.bump();
                ItemKind::Fn(Box::new(self.parse_fn()?))
            }
            TokenKind::Keyword(Keyword::Struct) => {
                self.bump();
                let ident = self.parse_ident()?;
                let generics = self.parse_generics()?;
                ItemKind::Struct(ident, generics, self.parse_struct_data()?)
            }
            TokenKind::Keyword(Keyword::Enum) => {
                self.bump();
                let ident = self.parse_ident()?;
                let generics = self.parse_generics()?;
                ItemKind::Enum(ident, generics, self.parse_enum_def()?)
            }
            TokenKind::Keyword(Keyword::Impl) => {
                self.bump();
                ItemKind::Impl(Box::new(self.parse_impl()?))
            }
            _ => {
                self.expected(Expected::Item);
                return Err(self.unexpected());
            }
        };
        Ok(Item {
            id: self.next_id(),
            attrs,
            vis,
            kind,
            span: lo.to(self.prev_token.span),
        })
    }

    /// Skips to the start of the next item. Delimited groups are skipped
    /// whole, so an item keyword inside a broken function body is ignored.
    fn recover_item(&mut self) {
        let mut depth = 0usize;
        loop {
            match self.token.kind {
                TokenKind::Eof => return,
                _ if depth == 0 && self.is_item_start() => return,
                TokenKind::LBrace | TokenKind::LParen | TokenKind::LBracket => depth += 1,
                TokenKind::RBrace | TokenKind::RParen | TokenKind::RBracket => {
                    depth = depth.saturating_sub(1);
                }
                _ => {}
            }
            self.bump();
        }
    }

    /// Skips to the next item of the enclosing `impl` block or to the `}`
    /// closing it. Always consumes at least one token unless already at
    /// that `}`.
    fn recover_impl_item(&mut self) {
        let mut depth = 0usize;
        let mut skipped_any = false;
        loop {
            match self.token.kind {
                TokenKind::Eof => return,
                TokenKind::RBrace if depth == 0 => return,
                _ if depth == 0 && skipped_any && self.is_item_start() => return,
                TokenKind::LBrace | TokenKind::LParen | TokenKind::LBracket => depth += 1,
                TokenKind::RBrace | TokenKind::RParen | TokenKind::RBracket => {
                    depth = depth.saturating_sub(1);
                }
                _ => {}
            }
            self.bump();
            skipped_any = true;
        }
    }

    fn parse_vis(&mut self) -> Visibility {
        if self.eat_noexpect(TokenKind::Keyword(Keyword::Pub)) {
            Visibility::Public(self.prev_token.span)
        } else {
            Visibility::Inherited
        }
    }

    /// Inner attributes `#![meta]` at the top of a file, each attached to the
    /// enclosing module. Distinguished from an outer `#[meta]` by the `!`.
    fn parse_inner_attrs(&mut self) -> PResult<Vec<Attribute>> {
        let mut attrs = Vec::new();
        while self.token.kind == TokenKind::Hash && self.look_ahead(1) == TokenKind::Bang {
            let lo = self.token.span;
            self.bump(); // `#`
            self.bump(); // `!`
            self.expect(TokenKind::LBracket)?;
            let meta = self.parse_meta_item()?;
            self.expect(TokenKind::RBracket)?;
            attrs.push(Attribute {
                meta,
                span: lo.to(self.prev_token.span),
            });
        }
        Ok(attrs)
    }

    fn parse_outer_attrs(&mut self) -> PResult<Vec<Attribute>> {
        let mut attrs = Vec::new();
        while self.token.kind == TokenKind::Hash {
            let lo = self.token.span;
            self.bump();
            self.expect(TokenKind::LBracket)?;
            let meta = self.parse_meta_item()?;
            self.expect(TokenKind::RBracket)?;
            attrs.push(Attribute {
                meta,
                span: lo.to(self.prev_token.span),
            });
        }
        Ok(attrs)
    }

    /// `path`, `path(inner, ...)` or `path = literal`.
    fn parse_meta_item(&mut self) -> PResult<MetaItem> {
        self.nested(Self::parse_meta_item_unnested)
    }

    fn parse_meta_item_unnested(&mut self) -> PResult<MetaItem> {
        let lo = self.token.span;
        let path = self.parse_path(PathStyle::Mod)?;
        let kind = if self.eat(TokenKind::LParen) {
            MetaItemKind::List(
                self.parse_delimited(TokenKind::RParen, Self::parse_meta_item_inner)?,
            )
        } else if self.eat(TokenKind::Eq) {
            MetaItemKind::NameValue(self.parse_lit()?)
        } else {
            MetaItemKind::Word
        };
        Ok(MetaItem {
            path,
            kind,
            span: lo.to(self.prev_token.span),
        })
    }

    fn parse_meta_item_inner(&mut self) -> PResult<MetaItemInner> {
        match self.parse_opt_signed_lit() {
            Some(lit) => Ok(MetaItemInner::Lit(lit)),
            None => Ok(MetaItemInner::MetaItem(self.parse_meta_item()?)),
        }
    }

    /// `a::b;` or `a::{b, c::{d, e}};`, after the `use`, as the paths it
    /// imports.
    fn parse_use(&mut self) -> PResult<Vec<UseTree>> {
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

    /// `name: ty = expr;`, after the `const`.
    fn parse_const(&mut self) -> PResult<ConstItem> {
        let ident = self.parse_ident()?;
        let ty = if self.eat(TokenKind::Colon) {
            Some(self.parse_ty()?)
        } else {
            None
        };
        self.expect(TokenKind::Eq)?;
        let expr = Box::new(self.parse_expr()?);
        self.expect_semi()?;
        Ok(ConstItem { ident, ty, expr })
    }

    /// `name<T>(params) -> ret { body }`, after the `fn`.
    fn parse_fn(&mut self) -> PResult<Fn> {
        let ident = self.parse_ident()?;
        let generics = self.parse_generics()?;
        self.expect(TokenKind::LParen)?;
        let inputs = self.parse_delimited(TokenKind::RParen, Self::parse_fn_param)?;
        let output = if self.eat(TokenKind::Arrow) {
            FnRetTy::Ty(Box::new(self.parse_ty()?))
        } else {
            FnRetTy::Default(self.prev_token.span.shrink_to_hi())
        };
        let body = Box::new(self.parse_block()?);
        Ok(Fn {
            ident,
            generics,
            decl: FnDecl { inputs, output },
            body,
        })
    }

    fn parse_fn_param(&mut self) -> PResult<Param> {
        let lo = self.token.span;
        // `self` alone, as the first parameter of a method: its type is the
        // impl's type, so it reads as `self: Self`.
        if self.token.kind == TokenKind::Ident(SpecialIdent::SelfValue.as_ref())
            && matches!(self.look_ahead(1), TokenKind::Comma | TokenKind::RParen)
        {
            let pat = self.parse_pat()?;
            let path = Path::single(self.next_id(), Ident::self_type(pat.span));
            let ty = Ty {
                kind: TyKind::Path(path),
                span: pat.span,
            };
            return Ok(Param { pat, ty, span: lo });
        }
        let pat = self.parse_pat()?;
        self.expect(TokenKind::Colon)?;
        let ty = self.parse_ty()?;
        Ok(Param {
            pat,
            ty,
            span: lo.to(self.prev_token.span),
        })
    }

    /// `<T> Type<T> { fns }`, after the `impl`.
    fn parse_impl(&mut self) -> PResult<Impl> {
        let generics = self.parse_generics()?;
        let self_ty = self.parse_ty()?;
        self.expect(TokenKind::LBrace)?;
        let mut items = Vec::new();
        while !self.eat(TokenKind::RBrace) {
            if self.is_at_end() {
                return Err(self.unexpected());
            }
            let item = match self.parse_item() {
                Ok(item) => item,
                Err(diag) => {
                    // Skip the broken function and carry on with the next
                    // one, so the rest of the block is still parsed.
                    self.report(diag);
                    self.recover_impl_item();
                    continue;
                }
            };
            if let ItemKind::Fn(_) = item.kind {
                items.push(item);
            } else {
                self.report(
                    Diag::error(
                        "only functions can be declared in an `impl` block",
                        item.span,
                    )
                    .with_label(item.span, "not a function"),
                );
            }
        }
        Ok(Impl {
            generics,
            self_ty,
            items,
        })
    }

    /// `<T, U>` after a declaration's name, if present.
    fn parse_generics(&mut self) -> PResult<Generics> {
        let lo = self.token.span;
        if !self.eat(TokenKind::Lt) {
            return Ok(Generics {
                params: Vec::new(),
                span: self.prev_token.span.shrink_to_hi(),
            });
        }
        let params = self.parse_delimited(TokenKind::Gt, |this| {
            let ident = this.parse_ident()?;
            // `T!=default` lexes its `!=` as one token.
            this.split_token(TokenKind::BangEq, TokenKind::Bang, TokenKind::Eq);
            let required = this.eat(TokenKind::Bang);
            let default = if this.eat(TokenKind::Eq) {
                Some(this.parse_ty()?)
            } else {
                None
            };
            Ok(GenericParam {
                id: this.next_id(),
                ident,
                required,
                default,
            })
        })?;
        Ok(Generics {
            params,
            span: lo.to(self.prev_token.span),
        })
    }

    /// The body of a struct: `{ fields }`, `(fields);` or `;`.
    fn parse_struct_data(&mut self) -> PResult<VariantData> {
        if self.eat(TokenKind::LBrace) {
            Ok(VariantData::Struct(self.parse_record_fields()?))
        } else if self.eat(TokenKind::LParen) {
            let fields = self.parse_tuple_fields()?;
            self.expect_semi()?;
            Ok(VariantData::Tuple(fields))
        } else if self.eat(TokenKind::Semi) {
            Ok(VariantData::Unit)
        } else {
            Err(self.unexpected())
        }
    }

    /// Named fields up to the closing `}`. Unlike Rust, separating commas
    /// are optional: fields may be listed one per line.
    fn parse_record_fields(&mut self) -> PResult<Vec<FieldDef>> {
        let mut fields = Vec::new();
        while !self.eat(TokenKind::RBrace) {
            let lo = self.token.span;
            let attrs = self.parse_outer_attrs()?;
            let vis = self.parse_vis();
            let ident = self.parse_ident()?;
            self.expect(TokenKind::Colon)?;
            let ty = self.parse_ty()?;
            fields.push(FieldDef {
                attrs,
                vis,
                ident: Some(ident),
                ty,
                span: lo.to(self.prev_token.span),
            });
            self.eat(TokenKind::Comma);
        }
        Ok(fields)
    }

    /// Unnamed fields up to the closing `)`.
    fn parse_tuple_fields(&mut self) -> PResult<Vec<FieldDef>> {
        self.parse_delimited(TokenKind::RParen, |this| {
            let lo = this.token.span;
            let attrs = this.parse_outer_attrs()?;
            let vis = this.parse_vis();
            let ty = this.parse_ty()?;
            Ok(FieldDef {
                attrs,
                vis,
                ident: None,
                ty,
                span: lo.to(this.prev_token.span),
            })
        })
    }

    /// `{ variants }`. As with struct fields, separating commas are optional.
    fn parse_enum_def(&mut self) -> PResult<EnumDef> {
        self.expect(TokenKind::LBrace)?;
        let mut variants = Vec::new();
        while !self.eat(TokenKind::RBrace) {
            variants.push(self.parse_variant()?);
            self.eat(TokenKind::Comma);
        }
        Ok(EnumDef { variants })
    }

    fn parse_variant(&mut self) -> PResult<Variant> {
        let lo = self.token.span;
        let attrs = self.parse_outer_attrs()?;
        let ident = self.parse_ident()?;
        let data = if self.eat(TokenKind::LParen) {
            VariantData::Tuple(self.parse_tuple_fields()?)
        } else if self.eat(TokenKind::LBrace) {
            VariantData::Struct(self.parse_record_fields()?)
        } else {
            VariantData::Unit
        };
        let discriminant = if self.eat(TokenKind::Eq) {
            Some(Box::new(self.parse_expr()?))
        } else {
            None
        };
        Ok(Variant {
            id: self.next_id(),
            attrs,
            ident,
            data,
            discriminant,
            span: lo.to(self.prev_token.span),
        })
    }
}
