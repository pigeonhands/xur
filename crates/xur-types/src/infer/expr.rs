//! Expressions.

use xur_ast::{BinOpKind, Expr, ExprKind, LitKind, Path, UnOp};
use xur_resolve::{DefKind, NativeFnId, PrimTy, Res};
use xur_span::Span;

use super::{Conv, FnCtxt, Ret, VarKind, erase_params};
use crate::native::{Arity, NativeCall, NativeParams};
use crate::results::TypeErrorKind;
use crate::ty::Ty;

impl FnCtxt<'_, '_> {
    /// Infers the type of `expr`, which its context expects to be
    /// `expected` if given, and records it.
    pub fn check_expr(&mut self, expr: &Expr, expected: Option<&Ty>) -> Ty {
        let ty = self.infer_expr(expr, expected);
        if let Some(expected) = expected {
            self.hint(expected, &ty);
        }
        self.record_expr(expr.id, &ty);
        ty
    }

    fn infer_expr(&mut self, expr: &Expr, expected: Option<&Ty>) -> Ty {
        match &expr.kind {
            ExprKind::Lit(lit) => self.lit_ty(&lit.kind),
            ExprKind::Path(path) => self.path_ty(path),
            ExprKind::Paren(inner) => self.check_expr(inner, expected),
            ExprKind::Tuple(elems) if elems.is_empty() => Ty::Unit,
            ExprKind::Tuple(elems) => {
                let expected = match expected.map(|t| self.table.shallow(t)) {
                    Some(Ty::Tuple(tys)) if tys.len() == elems.len() => tys,
                    _ => Vec::new(),
                };
                Ty::Tuple(
                    elems
                        .iter()
                        .enumerate()
                        .map(|(i, e)| self.check_expr(e, expected.get(i)))
                        .collect(),
                )
            }
            ExprKind::List(elems) => self.list_ty(elems, expected),
            ExprKind::Map(entries) => {
                let (k_hint, v_hint) = match expected.map(|t| self.table.shallow(t)) {
                    Some(Ty::Map(k, v)) => (*k, *v),
                    _ => (self.table.fresh(), self.table.fresh()),
                };
                let k = self.elems_ty(entries.iter().map(|(k, _)| k), &k_hint);
                let v = self.elems_ty(entries.iter().map(|(_, v)| v), &v_hint);
                Ty::map(k, v)
            }
            ExprKind::Record(fields) => {
                for field in fields {
                    self.check_expr(&field.expr, None);
                }
                Ty::RECORD
            }
            ExprKind::Unary(op, operand) => {
                let ty = self.check_expr(operand, expected);
                match op {
                    UnOp::Not if matches!(self.table.shallow(&ty), Ty::Prim(PrimTy::Bool)) => {
                        Ty::BOOL
                    }
                    _ => ty,
                }
            }
            ExprKind::Binary(op, lhs, rhs) => self.binary_ty(op.kind, lhs, rhs, expected),
            ExprKind::Assign(place, value, _) => {
                let place_ty = self.check_expr(place, None);
                let value_ty = self.check_expr(value, Some(&place_ty));
                self.assign(place, &place_ty, &value_ty, value.span);
                Ty::Unit
            }
            // `place op= value` stores `place op value`, of which the place
            // is the left operand.
            ExprKind::AssignOp(op, place, value) => {
                let value_ty = self.binary_ty(op.kind, place, value, None);
                let place_ty = self.expr_ty_of(place);
                self.assign(place, &place_ty, &value_ty, expr.span);
                Ty::Unit
            }
            ExprKind::Range(start, end, _) => {
                let elem = self.table.fresh();
                for bound in [start, end].into_iter().flatten() {
                    self.check_expr(bound, Some(&elem));
                }
                if self.table.var_kind(&elem) == Some(VarKind::General) {
                    let int = self.table.fresh_kind(VarKind::Int);
                    self.table.unify(&elem, &int);
                }
                Ty::Range(Box::new(elem))
            }
            ExprKind::Call(callee, args) => self.call_ty(expr.span, callee, args),
            ExprKind::MethodCall(call) => self.method_call_ty(expr.id, call),
            ExprKind::Struct(lit) => self.struct_lit_ty(lit),
            ExprKind::Field(base, ident) => {
                let base = self.check_expr(base, None);
                let name = ident.name.as_str();
                let ty = self.field_ty(&base, name);
                if ty.is_unknown() && self.has_no_field(&base, name) {
                    let base = self.table.shallow(&base);
                    let similar =
                        super::method::similar(name, crate::members::field_names(self.env, &base));
                    self.error(
                        ident.span,
                        TypeErrorKind::NoField {
                            base,
                            name: name.to_owned(),
                            similar,
                        },
                    );
                }
                ty
            }
            ExprKind::Deref(inner) => {
                let ty = self.check_expr(inner, None);
                match self.table.shallow(&ty) {
                    Ty::Ptr(target) => *target,
                    _ => Ty::Unknown,
                }
            }
            ExprKind::Try(inner) => {
                let ty = self.check_expr(inner, None);
                self.try_output(&ty)
            }
            ExprKind::Index(base, index) => self.index_ty(base, index),
            ExprKind::Block(block) => self.check_block(block, expected),
            ExprKind::If(cond, then, otherwise) => {
                self.check_expr(cond, Some(&Ty::BOOL));
                match otherwise {
                    None => {
                        self.check_block(then, None);
                        Ty::Unit
                    }
                    Some(otherwise) => {
                        let then_ty = self.check_block(then, expected);
                        let else_ty = self.check_expr(otherwise, expected.or(Some(&then_ty)));
                        self.join(then_ty, else_ty, otherwise.span)
                    }
                }
            }
            ExprKind::Match(scrutinee, arms) => {
                let scrutinee = self.check_expr(scrutinee, None);
                let mut result = Ty::Never;
                for arm in arms {
                    self.check_pat(&arm.pat, &scrutinee);
                    let want = expected
                        .cloned()
                        .or_else(|| (!matches!(result, Ty::Never)).then(|| result.clone()));
                    let ty = self.check_expr(&arm.body, want.as_ref());
                    result = self.join(result, ty, arm.body.span);
                }
                result
            }
            ExprKind::ForLoop { pat, iter, body } => {
                let iter = self.check_expr(iter, None);
                let elem = self.elem_ty(&iter);
                self.check_pat(pat, &elem);
                self.loop_body(body, Ty::Unit);
                Ty::Unit
            }
            ExprKind::While(cond, body) => {
                self.check_expr(cond, Some(&Ty::BOOL));
                self.loop_body(body, Ty::Unit);
                Ty::Unit
            }
            ExprKind::Loop(body) => {
                let ty = expected.cloned().unwrap_or_else(|| self.table.fresh());
                if self.loop_body(body, ty.clone()) {
                    ty
                } else {
                    Ty::Never
                }
            }
            ExprKind::Closure(closure) => self.closure_ty(closure, expected),
            ExprKind::Break(value) => {
                let want = self.loops.last().map(|(ty, _)| ty.clone());
                match value {
                    Some(value) => {
                        self.check_expr(value, want.as_ref());
                    }
                    None => {
                        if let Some(want) = &want {
                            self.hint(want, &Ty::Unit);
                        }
                    }
                }
                if let Some(innermost) = self.loops.last_mut() {
                    innermost.1 = true;
                }
                Ty::Never
            }
            ExprKind::Continue => Ty::Never,
            ExprKind::Ret(value) => {
                let Some(Ret { ty: want, checked }) = self.ret_stack.last().cloned() else {
                    if let Some(value) = value {
                        self.check_expr(value, None);
                    }
                    return Ty::Never;
                };
                let (span, found) = match value {
                    Some(value) => (value.span, self.check_expr(value, Some(&want))),
                    None => {
                        self.hint(&want, &Ty::Unit);
                        (expr.span, Ty::Unit)
                    }
                };
                if let Some(checked) = &checked {
                    self.require(span, checked, &found, Conv::Xur);
                }
                Ty::Never
            }
            ExprKind::Cast(inner, ty) => {
                self.check_expr(inner, None);
                self.lower(ty)
            }
            ExprKind::Is(inner, pat) => {
                let ty = self.check_expr(inner, None);
                self.check_pat(pat, &ty);
                Ty::BOOL
            }
            ExprKind::TypeLiteral(_) => Ty::Prim(PrimTy::Type),
            ExprKind::Err => Ty::Unknown,
        }
    }

    pub fn lit_ty(&mut self, lit: &LitKind) -> Ty {
        match lit {
            LitKind::Str(_) => Ty::STR,
            LitKind::ByteStr(_) => Ty::BYTES,
            LitKind::Int(_) => self.table.fresh_kind(VarKind::Int),
            LitKind::Float(_) => self.table.fresh_kind(VarKind::Float),
            LitKind::Bool(_) => Ty::BOOL,
            LitKind::Err => Ty::Unknown,
        }
    }

    /// The type of two branches that meet, as an `if`'s or a `match`'s:
    /// `_` if they disagree, as nothing makes branches agree at runtime.
    /// Strict, that's an error at `b`, unless one is `()`: an `if` or
    /// `match` whose value isn't used.
    fn join(&mut self, a: Ty, b: Ty, b_span: Span) -> Ty {
        if matches!(self.table.shallow(&a), Ty::Never) {
            return b;
        }
        if self.table.unify(&a, &b) {
            return a;
        }
        let unit = |t: &Ty| matches!(t, Ty::Unit);
        if self.env.options.strict
            && !unit(&self.table.shallow(&a))
            && !unit(&self.table.shallow(&b))
            && !self.compatible(&a, &b, Conv::Xur)
        {
            self.error(
                b_span,
                TypeErrorKind::Mismatch {
                    expected: a,
                    found: b,
                },
            );
        }
        Ty::Unknown
    }

    /// The type the expressions `elems` share, each guided by `hint`: `hint`
    /// if there are none, `_` if they disagree.
    fn elems_ty<'a>(&mut self, elems: impl Iterator<Item = &'a Expr>, hint: &Ty) -> Ty {
        let mut joined = Ty::Never;
        for elem in elems {
            let ty = self.check_expr(elem, Some(hint));
            joined = self.join(joined, ty, elem.span);
        }
        match joined {
            Ty::Never => hint.clone(),
            ty => ty,
        }
    }

    /// The type of the list literal `[elems]`, as the runtime builds it.
    ///
    /// Where `[E]` is expected and every item can be an `E`, it's an `[E]`:
    /// where `[E]` is written, the runtime builds it as one, converting each
    /// item. Otherwise its type comes from its items: their own type if they
    /// share one, or untyped if they differ. Integer literals share any
    /// integer type, so a list of only integer literals waits for one, as
    /// the runtime does; mixed with other items, they're `i64`s.
    fn list_ty(&mut self, elems: &[Expr], expected: Option<&Ty>) -> Ty {
        let hint = match expected.map(|t| self.table.shallow(t)) {
            Some(Ty::List(elem)) => self.table.shallow(&elem),
            _ => self.table.fresh(),
        };
        let known = !matches!(hint, Ty::Var(_) | Ty::Unknown | Ty::Never | Ty::Untyped);
        // Without a type to guide them, the items are typed apart, so one
        // doesn't decide another's through a shared hint.
        let tys: Vec<Ty> = elems
            .iter()
            .map(|elem| self.check_expr(elem, known.then_some(&hint)))
            .collect();
        if tys.is_empty() {
            return Ty::list(hint);
        }
        if known && tys.iter().all(|ty| self.compatible(&hint, ty, Conv::Xur)) {
            return Ty::list(hint);
        }
        let all_int_literals = elems.iter().all(is_int_literal);
        let mut joined = Ty::Never;
        for (elem, ty) in elems.iter().zip(tys) {
            let ty = if all_int_literals {
                ty
            } else {
                self.int_or_float_default(&ty)
            };
            if matches!(self.table.shallow(&joined), Ty::Never) {
                joined = ty;
            } else if !self.table.unify(&joined, &ty) {
                if self.env.options.strict {
                    self.error(
                        elem.span,
                        TypeErrorKind::Mismatch {
                            expected: joined,
                            found: ty,
                        },
                    );
                }
                return Ty::list(Ty::Untyped);
            }
        }
        Ty::list(joined)
    }

    /// `place = value`. A variable or field with a written type requires
    /// the value to be one, and a variable without one a value of its first
    /// one's type. One that may change type takes whatever it is given, and
    /// is `_` once that was values of different types.
    ///
    /// Checks storing a value of type `value_ty`, written at `value_span`,
    /// in `place`, whose current type is `place_ty`.
    fn assign(&mut self, place: &Expr, place_ty: &Ty, value_ty: &Ty, value_span: Span) {
        match &place.kind {
            ExprKind::Path(path) => {
                let Some(Res::Local(id)) = self.env.resolutions.resolution_of(path.id) else {
                    return;
                };
                if let Some(written) = self.written.get(&id).cloned() {
                    self.require(value_span, &written, value_ty, Conv::Xur);
                } else if self.compatible(place_ty, value_ty, Conv::Xur) {
                } else if self.has_dynamic_typing || self.dynamic.contains(&id) {
                    self.locals.insert(id, Ty::Unknown);
                } else {
                    let kind = TypeErrorKind::ChangesType {
                        first: place_ty.clone(),
                        found: value_ty.clone(),
                    };
                    self.error(value_span, kind);
                }
            }
            ExprKind::Field(base, ident) => {
                let base = self.expr_ty_of(base);
                if let Some(written) = self.written_field_ty(&base, ident.name.as_str()) {
                    self.require(value_span, &written, value_ty, Conv::Xur);
                }
            }
            // An item stored in a list must be of its element type.
            ExprKind::Index(base, _) => {
                if let Ty::List(elem) = self.table.shallow(&self.expr_ty_of(base)) {
                    self.require(value_span, &elem, value_ty, Conv::Xur);
                }
            }
            _ => {}
        }
    }

    /// The type already inferred for `expr`.
    pub(super) fn expr_ty_of(&self, expr: &Expr) -> Ty {
        self.results
            .expr
            .get(&expr.id)
            .cloned()
            .unwrap_or(Ty::Unknown)
    }

    /// The written type of the field `name` of a struct of type `base`, as
    /// the runtime checks values stored in it.
    fn written_field_ty(&mut self, base: &Ty, name: &str) -> Option<Ty> {
        let Ty::Adt { def, .. } = self.table.shallow(base) else {
            return None;
        };
        let field = self
            .env
            .items
            .named_fields(def)?
            .iter()
            .find(|f| f.ident.is_some_and(|i| i.name.as_str() == name))?;
        Some(erase_params(&self.env.lower_ty(&field.ty, None)))
    }

    /// Checks a loop body; whether a `break` left it.
    fn loop_body(&mut self, body: &xur_ast::Block, break_ty: Ty) -> bool {
        self.loops.push((break_ty, false));
        self.check_block(body, None);
        self.loops.pop().is_some_and(|(_, broke)| broke)
    }

    fn binary_ty(&mut self, op: BinOpKind, lhs: &Expr, rhs: &Expr, expected: Option<&Ty>) -> Ty {
        use BinOpKind::*;
        match op {
            And | Or => {
                self.check_expr(lhs, Some(&Ty::BOOL));
                self.check_expr(rhs, Some(&Ty::BOOL));
                Ty::BOOL
            }
            Eq | Ne | Lt | Le | Gt | Ge => {
                let ty = self.check_expr(lhs, None);
                self.check_expr(rhs, Some(&ty));
                Ty::BOOL
            }
            Shl | Shr => {
                let ty = self.check_expr(lhs, expected);
                self.check_expr(rhs, None);
                ty
            }
            Add | Sub | Mul | Div | Rem | BitAnd | BitOr | BitXor => {
                let ty = self.check_expr(lhs, expected);
                self.check_expr(rhs, Some(&ty));
                ty
            }
        }
    }

    /// What `iterable` gives a `for` loop.
    pub fn elem_ty(&mut self, iterable: &Ty) -> Ty {
        match self.table.shallow(iterable) {
            Ty::List(elem) | Ty::Range(elem) => known(*elem),
            Ty::Prim(PrimTy::Bytes) => Ty::U8,
            Ty::Prim(PrimTy::Str) => Ty::STR,
            _ => Ty::Unknown,
        }
    }

    /// What `expr?` gives when `expr` has type `ty`.
    fn try_output(&mut self, ty: &Ty) -> Ty {
        match self.table.shallow(ty) {
            Ty::Adt { def, args }
                if Some(def) == self.env.option || Some(def) == self.env.result =>
            {
                args.into_iter().next().unwrap_or(Ty::Unknown)
            }
            _ => Ty::Unknown,
        }
    }

    fn index_ty(&mut self, base: &Expr, index: &Expr) -> Ty {
        let base = self.check_expr(base, None);
        let base = self.table.shallow(&base);
        let range = matches!(index.kind, ExprKind::Range(..));
        if let Ty::Map(key, value) = &base {
            self.check_expr(index, Some(key));
            return (**value).clone();
        }
        let index_ty = self.check_expr(index, None);
        if !range && self.table.var_kind(&index_ty) == Some(VarKind::Int) {
            self.table.unify(&index_ty, &Ty::I64);
        }
        match base {
            Ty::List(_) | Ty::Prim(PrimTy::Str | PrimTy::Bytes) if range => base,
            Ty::List(elem) => known(*elem),
            Ty::Prim(PrimTy::Str) => Ty::STR,
            Ty::Prim(PrimTy::Bytes) => Ty::U8,
            _ => Ty::Unknown,
        }
    }

    /// The type of a path used as a value.
    pub fn path_ty(&mut self, path: &Path) -> Ty {
        let Some(res) = self.env.resolutions.resolution_of(path.id) else {
            return Ty::Unknown;
        };
        match res {
            Res::Local(id) => self.locals.get(&id).cloned().unwrap_or(Ty::Unknown),
            Res::Def(DefKind::Fn, def) if self.env.is_decorated(def) => Ty::Unknown,
            Res::Def(DefKind::Fn, def) => {
                let turbofish = self.turbofish(path);
                match self.fn_instance(def, &turbofish) {
                    Some((params, ret)) => Ty::func(params, ret),
                    None => Ty::Unknown,
                }
            }
            Res::Def(DefKind::NativeFn(id), _) => {
                let np = self.fresh_native_params();
                let sig = self.env.native_sig(id, NativeCall::Path, &np);
                match sig.params {
                    Some(params) => Ty::func(params, sig.ret),
                    None => Ty::Unknown,
                }
            }
            Res::Def(DefKind::Const, def) => {
                let ty = self.env.const_ty(def);
                self.table.freshen(&ty)
            }
            Res::Def(DefKind::Variant | DefKind::Struct, def) => self.ctor_ty(def),
            Res::Def(DefKind::NativeVariant(id), _) => Ty::Native(id),
            Res::Def(DefKind::Mod, _) => Ty::Module,
            Res::Def(DefKind::NativeType(_) | DefKind::Enum | DefKind::TyParam, _)
            | Res::PrimTy(_) => Ty::Prim(PrimTy::Type),
            Res::TyParamAssoc(..) | Res::Err => Ty::Unknown,
        }
    }

    /// The generic arguments written on a path's last segment.
    pub fn turbofish(&mut self, path: &Path) -> Vec<Ty> {
        let args = path.segments.last().and_then(|seg| seg.args.as_ref());
        match args {
            Some(args) => args.args.iter().map(|ty| self.lower(ty)).collect(),
            None => Vec::new(),
        }
    }

    /// A struct's or variant's constructor as a value: the type itself for
    /// one without fields, else a function from its fields to it.
    fn ctor_ty(&mut self, def: xur_resolve::DefId) -> Ty {
        let Some(adt) = self.env.adt_of(def) else {
            return Ty::Unknown;
        };
        let (ty, subst) = self.fresh_adt(adt);
        match self.env.items.get(def) {
            Some(xur_resolve::ItemRef::Ctor {
                data: xur_ast::VariantData::Tuple(fields),
                ..
            }) => {
                let params = fields
                    .iter()
                    .map(|f| self.env.lower_ty(&f.ty, None).subst(&subst))
                    .collect();
                Ty::func(params, ty)
            }
            // A struct with named fields, named as a value, is the type.
            Some(xur_resolve::ItemRef::Ctor {
                data: xur_ast::VariantData::Struct(_),
                ..
            }) if matches!(
                self.env.resolutions.definitions().get(def).kind,
                DefKind::Struct
            ) =>
            {
                Ty::Prim(PrimTy::Type)
            }
            _ => ty,
        }
    }

    /// `adt` with fresh type arguments, and the substitution for them.
    pub fn fresh_adt(&mut self, adt: xur_resolve::DefId) -> (Ty, Vec<(xur_resolve::DefId, Ty)>) {
        let params: Vec<_> = self.env.params_of(adt).iter().map(|p| p.def).collect();
        let subst = self.instantiate(&params);
        let args = subst.iter().map(|(_, t)| t.clone()).collect();
        (Ty::Adt { def: adt, args }, subst)
    }

    /// The parameter and return types of the function `def`, its type
    /// parameters instantiated (`turbofish` gives its own, in order).
    pub fn fn_instance(
        &mut self,
        def: xur_resolve::DefId,
        turbofish: &[Ty],
    ) -> Option<(Vec<Ty>, Ty)> {
        let (params, ret, _, _) = self.fn_instance_full(def, turbofish)?;
        Some((params, ret))
    }

    /// The parameter types of the function `def` as the runtime checks the
    /// arguments: written, with type parameters erased.
    pub fn checked_params(&self, def: xur_resolve::DefId) -> Option<Vec<Ty>> {
        if self.env.is_decorated(def) {
            return None;
        }
        let sig = self.env.fn_sig(def)?;
        Some(sig.params.iter().map(erase_params).collect())
    }

    /// The parameter types of the native function `id` called as `call`,
    /// as it converts its arguments: type parameters as `_`.
    pub fn checked_native_params(&self, id: NativeFnId, call: NativeCall) -> Option<Vec<Ty>> {
        self.env
            .native_sig(id, call, &NativeParams::unknown())
            .params
    }

    /// Like [`Self::fn_instance`], also giving the parameter names and
    /// whether the first parameter is `self`.
    pub fn fn_instance_full(
        &mut self,
        def: xur_resolve::DefId,
        turbofish: &[Ty],
    ) -> Option<(Vec<Ty>, Ty, Vec<String>, bool)> {
        let sig = self.env.fn_sig(def)?;
        let mut subst = self.instantiate(&sig.impl_params);
        for (i, &param) in sig.fn_params.iter().enumerate() {
            let ty = match turbofish.get(i) {
                Some(ty) => ty.clone(),
                None => self.table.fresh(),
            };
            subst.push((param, ty));
        }
        let params = sig
            .params
            .iter()
            .map(|t| {
                let t = t.subst(&subst);
                self.table.freshen(&t)
            })
            .collect();
        let ret = sig.ret.subst(&subst);
        let ret = self.table.freshen(&ret);
        Some((params, ret, sig.param_names, sig.has_self))
    }

    /// Native type parameters that are all fresh.
    pub fn fresh_native_params(&mut self) -> NativeParams {
        NativeParams {
            t: self.table.fresh(),
            u: self.table.fresh(),
            k: self.table.fresh(),
            v: self.table.fresh(),
            module: None,
        }
    }

    fn call_ty(&mut self, span: Span, callee: &Expr, args: &[Expr]) -> Ty {
        // A native function with a turbofish but no known return type
        // returns what the turbofish names, as `json::parse::<User>(..)`.
        if let ExprKind::Path(path) = &callee.kind
            && let Some(Res::Def(DefKind::NativeFn(id), _)) =
                self.env.resolutions.resolution_of(path.id)
        {
            let np = self.fresh_native_params();
            let sig = self.env.native_sig(id, NativeCall::Path, &np);
            let turbofish = self.turbofish(path);
            let ret = match turbofish.first() {
                Some(ty) if sig.ret.is_unknown() => ty.clone(),
                _ => sig.ret.clone(),
            };
            let callee_ty = match &sig.params {
                Some(params) => Ty::func(params.clone(), ret.clone()),
                None => Ty::Unknown,
            };
            self.record_expr(callee.id, &callee_ty);
            let checked = self.checked_native_params(id, NativeCall::Path);
            self.check_args(
                args,
                sig.params.as_deref().unwrap_or(&[]),
                checked.as_deref(),
                Conv::Native,
            );
            self.check_arity(span, &path_name(path), sig.arity, args.len());
            return ret;
        }
        // A native enum's variant called as its constructor, as
        // `Protection::Constants(..)`, makes a value of the enum.
        if let ExprKind::Path(path) = &callee.kind
            && let Some(Res::Def(DefKind::NativeVariant(id) | DefKind::NativeType(id), _)) =
                self.env.resolutions.resolution_of(path.id)
        {
            self.check_expr(callee, None);
            self.check_args(args, &[], None, Conv::Native);
            return Ty::Native(id);
        }
        let callee_ty = self.check_expr(callee, None);
        let checked = self.callee_checked_params(callee);
        match self.int_or_float_default(&callee_ty) {
            Ty::Fn { params, ret } => {
                self.check_args(args, &params, checked.as_deref(), Conv::Xur);
                // Only a function named by its path is sure to take exactly
                // its parameters: a variable may hold a native function with
                // optional ones.
                if let ExprKind::Path(path) = &callee.kind
                    && checked.is_some()
                {
                    let arity = Arity::exact(params.len());
                    self.check_arity(span, &path_name(path), Some(arity), args.len());
                }
                *ret
            }
            other => {
                if not_callable(&other) {
                    self.error(callee.span, TypeErrorKind::NotCallable { callee: other });
                }
                self.check_args(args, &[], None, Conv::Xur);
                Ty::Unknown
            }
        }
    }

    /// Reports a call of `callee` with `found` arguments if it takes some
    /// other number.
    pub(crate) fn check_arity(
        &mut self,
        span: Span,
        callee: &str,
        arity: Option<Arity>,
        found: usize,
    ) {
        if let Some(arity) = arity
            && !arity.accepts(found)
        {
            self.error(
                span,
                TypeErrorKind::ArgCount {
                    callee: callee.to_owned(),
                    min: arity.min,
                    max: arity.max,
                    found,
                },
            );
        }
    }

    /// The checked parameter types of what `callee` names, if it names a
    /// function or a tuple struct or variant.
    fn callee_checked_params(&self, callee: &Expr) -> Option<Vec<Ty>> {
        let ExprKind::Path(path) = &callee.kind else {
            return None;
        };
        match self.env.resolutions.resolution_of(path.id)? {
            Res::Def(DefKind::Fn, def) => self.checked_params(def),
            Res::Def(DefKind::Variant | DefKind::Struct, def) => match self.env.items.get(def)? {
                xur_resolve::ItemRef::Ctor {
                    data: xur_ast::VariantData::Tuple(fields),
                    ..
                } => Some(
                    fields
                        .iter()
                        .map(|f| erase_params(&self.env.lower_ty(&f.ty, None)))
                        .collect(),
                ),
                _ => None,
            },
            _ => None,
        }
    }

    /// Checks call arguments: `hints` are the parameter types inference
    /// goes by, `checked` the types the arguments must have, where known.
    pub fn check_args(&mut self, args: &[Expr], hints: &[Ty], checked: Option<&[Ty]>, conv: Conv) {
        for (i, arg) in args.iter().enumerate() {
            let ty = self.check_expr(arg, hints.get(i));
            if let Some(want) = checked.and_then(|c| c.get(i)) {
                self.require(arg.span, want, &ty, conv);
            }
        }
    }

    fn struct_lit_ty(&mut self, lit: &xur_ast::StructExpr) -> Ty {
        let res = self.env.resolutions.resolution_of(lit.path.id);
        let def = match res {
            Some(Res::Def(DefKind::Struct | DefKind::Variant, def)) => def,
            Some(Res::Def(DefKind::NativeType(id) | DefKind::NativeVariant(id), _)) => {
                for field in &lit.fields {
                    self.check_expr(&field.expr, None);
                }
                return Ty::Native(id);
            }
            _ => {
                for field in &lit.fields {
                    self.check_expr(&field.expr, None);
                }
                return Ty::Unknown;
            }
        };
        let Some(adt) = self.env.adt_of(def) else {
            return Ty::Unknown;
        };
        let turbofish = self.turbofish(&lit.path);
        let (ty, mut subst) = self.fresh_adt(adt);
        for ((_, var), written) in subst.iter_mut().zip(&turbofish) {
            self.table.unify(var, written);
        }
        let fields = self.env.items.named_fields(def).unwrap_or(&[]);
        for field in &lit.fields {
            let want = fields
                .iter()
                .find(|f| f.ident.is_some_and(|i| i.name == field.ident.name))
                .map(|f| self.env.lower_ty(&f.ty, None).subst(&subst));
            let want = want.map(|t| self.table.freshen(&t));
            let found = self.check_expr(&field.expr, want.as_ref());
            if let Some(written) = fields
                .iter()
                .find(|f| f.ident.is_some_and(|i| i.name == field.ident.name))
            {
                let written = erase_params(&self.env.lower_ty(&written.ty, None));
                self.require(field.expr.span, &written, &found, Conv::Xur);
            }
        }
        ty
    }

    fn closure_ty(&mut self, closure: &xur_ast::Closure, expected: Option<&Ty>) -> Ty {
        let (want_params, want_ret) = match expected.map(|t| self.table.shallow(t)) {
            Some(Ty::Fn { params, ret }) => (params, Some(*ret)),
            _ => (Vec::new(), None),
        };
        let mut params = Vec::new();
        for (i, param) in closure.decl.inputs.iter().enumerate() {
            let written = self.env.lower_ty(&param.ty, self.self_ty.as_ref());
            let ty = match (written.is_unknown(), want_params.get(i)) {
                (true, Some(want)) => want.clone(),
                _ => self.table.freshen(&written),
            };
            self.check_pat(&param.pat, &ty);
            self.note_written(&param.pat, &param.ty, &ty);
            params.push(ty);
        }
        let (ret, checked) = match &closure.decl.output {
            xur_ast::FnRetTy::Ty(ty) => {
                let ret = self.lower(ty);
                let checked = erase_params(&ret);
                (ret, Some(checked))
            }
            xur_ast::FnRetTy::Default(_) => (want_ret.unwrap_or_else(|| self.table.fresh()), None),
        };
        // `return` in the body leaves the closure, and loops outside it
        // can't be broken from inside.
        self.ret_stack.push(Ret {
            ty: ret.clone(),
            checked: checked.clone(),
        });
        let loops = std::mem::take(&mut self.loops);
        let body = self.check_expr(&closure.body, Some(&ret));
        let ret = match &checked {
            Some(checked) => {
                self.require(closure.body.span, checked, &body, Conv::Xur);
                ret
            }
            // Without a written return type, the closure returns what its
            // body gives, whatever the context hoped for.
            None if self.table.unify(&ret, &body) => ret,
            None => body,
        };
        self.loops = loops;
        self.ret_stack.pop();
        Ty::func(params, ret)
    }
}

/// A path as written, for messages: `io::println`.
fn path_name(path: &Path) -> String {
    path.segments
        .iter()
        .map(|seg| seg.ident.name.as_str())
        .collect::<Vec<_>>()
        .join("::")
}

/// Whether values of type `ty` are sure not to be callable: only functions,
/// closures, constructors and pointers are.
fn not_callable(ty: &Ty) -> bool {
    match ty {
        Ty::Prim(prim) => !matches!(prim, PrimTy::Type),
        Ty::Tuple(_) | Ty::List(_) | Ty::Map(..) | Ty::Range(_) | Ty::Adt { .. } => true,
        Ty::Native(_) => true,
        _ => false,
    }
}

/// An integer literal, `5` or `-5`.
fn is_int_literal(expr: &Expr) -> bool {
    match &expr.kind {
        ExprKind::Lit(lit) => matches!(lit.kind, xur_ast::LitKind::Int(_)),
        ExprKind::Unary(UnOp::Neg, operand) => is_int_literal(operand),
        _ => false,
    }
}

/// The type of an item of a list of `elem`s: anything, if it's untyped.
pub(crate) fn known(elem: Ty) -> Ty {
    match elem {
        Ty::Untyped => Ty::Unknown,
        elem => elem,
    }
}
