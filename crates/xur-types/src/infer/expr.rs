//! Expressions.

use xur_ast::{BinOpKind, Expr, ExprKind, LitKind, Path, UnOp};
use xur_resolve::{DefKind, PrimTy, Res};

use super::{FnCtxt, VarKind};
use crate::native::{NativeCall, NativeParams};
use crate::ty::Ty;

impl FnCtxt<'_, '_> {
    /// Infers the type of `expr`, which its context expects to be
    /// `expected` if given, and records it.
    pub fn check_expr(&mut self, expr: &Expr, expected: Option<&Ty>) -> Ty {
        let ty = self.infer_expr(expr, expected);
        if let Some(expected) = expected {
            self.coerce(expr.span, expected, &ty);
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
            ExprKind::List(elems) => {
                let elem = match expected.map(|t| self.table.shallow(t)) {
                    Some(Ty::List(elem)) => *elem,
                    _ => self.table.fresh(),
                };
                for e in elems {
                    self.check_expr(e, Some(&elem));
                }
                Ty::list(elem)
            }
            ExprKind::Map(entries) => {
                let (k, v) = match expected.map(|t| self.table.shallow(t)) {
                    Some(Ty::Map(k, v)) => (*k, *v),
                    _ => (self.table.fresh(), self.table.fresh()),
                };
                for (key, value) in entries {
                    self.check_expr(key, Some(&k));
                    self.check_expr(value, Some(&v));
                }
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
                let ty = self.check_expr(place, None);
                self.check_expr(value, Some(&ty));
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
            ExprKind::Call(callee, args) => self.call_ty(callee, args),
            ExprKind::MethodCall(call) => self.method_call_ty(expr.id, call),
            ExprKind::Struct(lit) => self.struct_lit_ty(lit),
            ExprKind::Field(base, ident) => {
                let base = self.check_expr(base, None);
                self.field_ty(&base, ident.name.as_str())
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
                        self.join(then_ty, else_ty)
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
                    result = self.join(result, ty);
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
                            self.coerce(expr.span, want, &Ty::Unit);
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
                let want = self.ret_stack.last().cloned();
                match value {
                    Some(value) => {
                        self.check_expr(value, want.as_ref());
                    }
                    None => {
                        if let Some(want) = &want {
                            self.coerce(expr.span, want, &Ty::Unit);
                        }
                    }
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

    /// The type of two branches that meet, as an `if`'s or a `match`'s.
    fn join(&mut self, a: Ty, b: Ty) -> Ty {
        if matches!(self.table.shallow(&a), Ty::Never) {
            return b;
        }
        self.table.unify(&a, &b);
        a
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
            Ty::List(elem) | Ty::Range(elem) => *elem,
            Ty::Prim(PrimTy::Bytes) => Ty::U8,
            Ty::Prim(PrimTy::Str) => Ty::STR,
            _ => Ty::Unknown,
        }
    }

    /// What `expr?` gives when `expr` has type `ty`.
    fn try_output(&mut self, ty: &Ty) -> Ty {
        match self.table.shallow(ty) {
            Ty::Adt { def, args } if def == self.env.option || def == self.env.result => {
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
            Ty::List(elem) => *elem,
            Ty::Prim(PrimTy::Str) => Ty::STR,
            Ty::Prim(PrimTy::Bytes) => Ty::U8,
            _ => Ty::Unknown,
        }
    }

    /// The type of a path used as a value.
    pub fn path_ty(&mut self, path: &Path) -> Ty {
        let Some(&res) = self.env.resolutions.res.get(&path.id) else {
            return Ty::Unknown;
        };
        match res {
            Res::Local(id) => self.locals.get(&id).cloned().unwrap_or(Ty::Unknown),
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
        }
    }

    fn call_ty(&mut self, callee: &Expr, args: &[Expr]) -> Ty {
        // A native function with a turbofish but no known return type
        // returns what the turbofish names, as `json::parse::<User>(..)`.
        if let ExprKind::Path(path) = &callee.kind
            && let Some(&Res::Def(DefKind::NativeFn(id), _)) =
                self.env.resolutions.res.get(&path.id)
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
            self.check_args(args, sig.params.as_deref().unwrap_or(&[]));
            return ret;
        }
        let callee_ty = self.check_expr(callee, None);
        match self.table.shallow(&callee_ty) {
            Ty::Fn { params, ret } => {
                self.check_args(args, &params);
                *ret
            }
            _ => {
                self.check_args(args, &[]);
                Ty::Unknown
            }
        }
    }

    /// Checks call arguments against the parameter types, where known.
    pub fn check_args(&mut self, args: &[Expr], params: &[Ty]) {
        for (i, arg) in args.iter().enumerate() {
            self.check_expr(arg, params.get(i));
        }
    }

    fn struct_lit_ty(&mut self, lit: &xur_ast::StructExpr) -> Ty {
        let res = self.env.resolutions.res.get(&lit.path.id).copied();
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
            self.check_expr(&field.expr, want.as_ref());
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
            params.push(ty);
        }
        let ret = match &closure.decl.output {
            xur_ast::FnRetTy::Ty(ty) => self.lower(ty),
            xur_ast::FnRetTy::Default(_) => want_ret.unwrap_or_else(|| self.table.fresh()),
        };
        // `return` in the body leaves the closure, and loops outside it
        // can't be broken from inside.
        self.ret_stack.push(ret.clone());
        let loops = std::mem::take(&mut self.loops);
        self.check_expr(&closure.body, Some(&ret));
        self.loops = loops;
        self.ret_stack.pop();
        Ty::func(params, ret)
    }
}
