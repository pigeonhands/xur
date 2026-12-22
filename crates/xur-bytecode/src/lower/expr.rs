//! Lowering expressions, statements and control flow.

use std::collections::HashSet;
use std::sync::Arc;

use xur_ast::visit::{self, Visitor};
use xur_ast::{
    Arm, Attribute, BinOpKind, Block as AstBlock, Closure, Expr, ExprKind, GenericArgs, LitKind,
    Local, NodeId, Pat, PatKind, Path, RangeLimits, StmtKind, StructExpr, Ty, TyKind, UnOp,
    VariantData,
};
use xur_resolve::{DefId, DefKind, NativeTypeId, Res, RtType};
use xur_span::{Span, Symbol};

use super::{LoopScope, Lowerer};
use crate::ir::{
    BlockId, Constant, DefRef, FieldSlot, InstKind, LitElem, RecordFields, Reg, Terminator, TypeArg,
};
use crate::types::prim_rt_type;
use xur_resolve::ItemRef;

impl<'a> Lowerer<'a> {
    /// The fields of the struct or variant `def`. Borrowed from the item
    /// index rather than from the lowerer, so it can be held while lowering.
    pub(super) fn ctor_shape(&self, def: DefId) -> Option<&'a VariantData> {
        match self.items.get(def)? {
            ItemRef::Ctor { data, .. } => Some(data),
            _ => None,
        }
    }
}

impl Lowerer<'_> {
    /// Lowers `expr`, returning the register that holds its value.
    pub(super) fn expr(&mut self, expr: &Expr) -> Reg {
        let span = expr.span;
        match &expr.kind {
            ExprKind::Lit(lit) => match &lit.kind {
                LitKind::Str(s) => self.constant(Constant::Str((**s).into()), span),
                LitKind::ByteStr(bytes) => self.constant(Constant::Bytes(Arc::clone(bytes)), span),
                &LitKind::Int(i) => match Constant::int(i) {
                    Some(constant) => self.constant(constant, span),
                    None => self.error(format!("{i} does not fit in a Xur integer"), span),
                },
                LitKind::Float(digits) => match digits.parse() {
                    Ok(f) => self.constant(Constant::Float(f), span),
                    Err(_) => self.error("invalid float literal", span),
                },
                &LitKind::Bool(b) => self.constant(Constant::Bool(b), span),
                LitKind::Err => self.error("invalid literal", span),
            },
            ExprKind::Path(path) => self.path(path),
            ExprKind::Paren(inner) => self.expr(inner),
            ExprKind::Tuple(items) if items.is_empty() => self.unit(span),
            ExprKind::Tuple(items) => {
                let items = self.exprs(items);
                let dst = self.new_reg();
                self.emit(InstKind::Tuple { dst, items }, span);
                dst
            }
            ExprKind::List(items) => self.list(items, None, span),
            ExprKind::Map(pairs) => {
                let mut entries = Vec::with_capacity(pairs.len() * 2);
                for (key, value) in pairs {
                    entries.push(self.expr(key));
                    entries.push(self.expr(value));
                }
                let dst = self.new_reg();
                self.emit(InstKind::Map { dst, entries }, span);
                dst
            }
            ExprKind::Unary(op, operand) => {
                let src = self.expr(operand);
                let dst = self.new_reg();
                self.emit(InstKind::Unary { dst, op: *op, src }, span);
                dst
            }
            ExprKind::Binary(op, lhs, rhs) => match op.kind {
                BinOpKind::And | BinOpKind::Or => self.short_circuit(op.kind, lhs, rhs, span),
                kind => {
                    let lhs = self.expr(lhs);
                    let rhs = self.expr(rhs);
                    let dst = self.new_reg();
                    self.emit(
                        InstKind::Binary {
                            dst,
                            op: kind,
                            lhs,
                            rhs,
                        },
                        span,
                    );
                    dst
                }
            },
            ExprKind::Assign(place, value, _) => self.assign(place, value, span),
            ExprKind::AssignOp(op, place, value) => self.assign_op(*op, place, value, span),
            ExprKind::Range(start, end, limits) => {
                let start = start.as_deref().map(|start| self.expr(start));
                let end = end.as_deref().map(|end| self.expr(end));
                let dst = self.new_reg();
                let inclusive = *limits == RangeLimits::Closed;
                self.emit(
                    InstKind::Range {
                        dst,
                        start,
                        end,
                        inclusive,
                    },
                    span,
                );
                dst
            }
            ExprKind::Call(callee, args) => self.call(callee, args, span),
            ExprKind::Struct(literal) => self.struct_literal(literal, span),
            ExprKind::Record(fields) => {
                let fields: Vec<_> = fields
                    .iter()
                    .map(|f| (f.ident.name, self.expr(&f.expr)))
                    .collect();
                let dst = self.new_reg();
                self.emit(InstKind::RecordLit { dst, fields }, span);
                dst
            }
            ExprKind::MethodCall(call) => {
                let receiver = self.expr(&call.receiver);
                let args = self.exprs(&call.args);
                let dst = self.new_reg();
                let method = call.seg.ident.name;
                let type_args = call
                    .seg
                    .args
                    .as_ref()
                    .map(|a| self.type_args(a))
                    .unwrap_or_default();
                self.emit(
                    InstKind::MethodCall {
                        dst,
                        receiver,
                        method,
                        args,
                        type_args,
                    },
                    span,
                );
                dst
            }
            ExprKind::Field(base, field) => {
                let base = self.expr(base);
                let dst = self.new_reg();
                self.emit(
                    InstKind::Field {
                        dst,
                        base,
                        field: field.name,
                        slot: FieldSlot::default(),
                    },
                    span,
                );
                dst
            }
            ExprKind::Index(base, index) => {
                let base = self.expr(base);
                let index = self.expr(index);
                let dst = self.new_reg();
                self.emit(InstKind::Index { dst, base, index }, span);
                dst
            }
            ExprKind::Deref(inner) => {
                let ptr = self.expr(inner);
                let dst = self.new_reg();
                self.emit(InstKind::Deref { dst, ptr }, span);
                dst
            }
            ExprKind::Try(inner) => self.try_(inner, span),
            ExprKind::Block(block) => self.block_value(block),
            ExprKind::If(cond, then, otherwise) => self.if_(cond, then, otherwise.as_deref(), span),
            ExprKind::Match(scrutinee, arms) => self.match_(scrutinee, arms, span),
            ExprKind::ForLoop { pat, iter, body } => self.for_(pat, iter, body, span),
            ExprKind::While(cond, body) => self.while_(cond, body, span),
            ExprKind::Loop(body) => self.loop_(body, span),
            ExprKind::Closure(closure) => self.closure(closure, span),
            ExprKind::Break(value) => {
                let value = self.expr_or_unit(value.as_deref(), span);
                let Some(scope) = self.loops.last() else {
                    return self.error("`break` outside of a loop", span);
                };
                let (result, target) = (scope.result, scope.break_to);
                self.emit(
                    InstKind::Copy {
                        dst: result,
                        src: value,
                    },
                    span,
                );
                self.diverge(Terminator::Goto(target), span);
                self.unit(span)
            }
            ExprKind::Continue => {
                let Some(scope) = self.loops.last() else {
                    return self.error("`continue` outside of a loop", span);
                };
                let target = scope.continue_to;
                self.diverge(Terminator::Goto(target), span);
                self.unit(span)
            }
            ExprKind::Ret(value) => {
                let value = match value.as_deref() {
                    Some(value) => {
                        let ty = self.ret_ty.clone();
                        self.expr_typed(value, ty.as_ref())
                    }
                    None => self.unit(span),
                };
                self.ret(value, span);
                let dead = self.new_block();
                self.switch_to(dead);
                self.unit(span)
            }
            ExprKind::Is(inner, pat) => {
                let value = self.expr(inner);
                let dst = self.new_reg();
                let fail = self.new_block();
                let join = self.new_block();
                self.pat(pat, value, fail);
                self.emit(
                    InstKind::Const {
                        dst,
                        value: Constant::Bool(true),
                    },
                    span,
                );
                self.terminate(Terminator::Goto(join), span);
                self.switch_to(fail);
                self.emit(
                    InstKind::Const {
                        dst,
                        value: Constant::Bool(false),
                    },
                    span,
                );
                self.terminate(Terminator::Goto(join), span);
                self.switch_to(join);
                dst
            }
            ExprKind::Cast(inner, ty) => {
                let src = self.expr(inner);
                let dst = self.new_reg();
                self.emit(InstKind::Copy { dst, src }, span);
                self.check_type_coerce(dst, ty, span);
                dst
            }
            ExprKind::TypeLiteral(ty) => {
                let dst = self.new_reg();
                if let Some(rt) = self.rt_type(ty) {
                    self.emit(InstKind::TypeLiteral { dst, ty: rt }, span);
                } else {
                    self.emit(
                        InstKind::TypeLiteral {
                            dst,
                            ty: RtType::Any,
                        },
                        span,
                    );
                }
                dst
            }
            ExprKind::Err => self.error("invalid expression", span),
        }
    }

    fn exprs(&mut self, exprs: &[Expr]) -> Vec<Reg> {
        exprs.iter().map(|expr| self.expr(expr)).collect()
    }

    /// A path in value position.
    fn path(&mut self, path: &Path) -> Reg {
        let span = path.span;
        let res = self
            .resolutions
            .res
            .get(&path.id)
            .copied()
            .unwrap_or(Res::Err);
        let def = match res {
            Res::Local(binding) => match self.locals.get(&binding) {
                Some(&reg) => return reg,
                None => return self.error("use of a variable from outside this function", span),
            },
            Res::Def(DefKind::Fn, def) => DefRef::Fn(def),
            Res::Def(DefKind::NativeFn(id), _) => DefRef::Native(id),
            Res::Def(DefKind::Const, def) => DefRef::Const(def),
            Res::Def(DefKind::Mod, def) => DefRef::Module(def),
            Res::Def(DefKind::NativeVariant(_), def)
                if self.resolutions.repr_values.contains_key(&def) =>
            {
                let dst = self.new_reg();
                self.emit(
                    InstKind::Adt {
                        dst,
                        ctor: def,
                        fields: Vec::new(),
                    },
                    span,
                );
                return dst;
            }
            // A unit variant of a native enum; the VM rejects other kinds.
            Res::Def(DefKind::NativeVariant(ty), def) => {
                let variant = Some(self.resolutions.defs.get(def).name);
                return self.record(ty, variant, RecordFields::Positional(Vec::new()), span);
            }
            Res::Def(DefKind::Struct | DefKind::Variant, def) => match self.ctor_shape(def) {
                Some(VariantData::Unit) => {
                    let dst = self.new_reg();
                    self.emit(
                        InstKind::Adt {
                            dst,
                            ctor: def,
                            fields: Vec::new(),
                        },
                        span,
                    );
                    return dst;
                }
                Some(VariantData::Tuple(_)) => DefRef::Ctor(def),
                _ => {
                    let name = self.resolutions.defs.get(def).name.to_string();
                    let dst = self.new_reg();
                    self.emit(
                        InstKind::TypeLiteral {
                            dst,
                            ty: RtType::Adt {
                                def,
                                name,
                                args: Vec::new(),
                            },
                        },
                        span,
                    );
                    return dst;
                }
            },
            Res::PrimTy(prim) => {
                let dst = self.new_reg();
                self.emit(
                    InstKind::TypeLiteral {
                        dst,
                        ty: prim_rt_type(prim),
                    },
                    span,
                );
                return dst;
            }
            Res::Def(DefKind::Enum, def) => {
                let name = self.resolutions.defs.get(def).name.to_string();
                let dst = self.new_reg();
                self.emit(
                    InstKind::TypeLiteral {
                        dst,
                        ty: RtType::Adt {
                            def,
                            name,
                            args: Vec::new(),
                        },
                    },
                    span,
                );
                return dst;
            }
            Res::Def(DefKind::NativeType(id), def) => {
                let name = self.resolutions.defs.get(def).name.to_string();
                let dst = self.new_reg();
                self.emit(
                    InstKind::TypeLiteral {
                        dst,
                        ty: RtType::Native { id, name },
                    },
                    span,
                );
                return dst;
            }
            Res::TyParamAssoc(..) => {
                return self.error("type parameter associated functions must be called", span);
            }
            Res::Err => return self.error("unresolved name", span),
            other => {
                return self.error(format!("expected a value, found a {}", other.descr()), span);
            }
        };
        let dst = self.new_reg();
        self.emit(InstKind::Def { dst, def }, span);
        dst
    }

    fn record(
        &mut self,
        ty: NativeTypeId,
        variant: Option<Symbol>,
        fields: RecordFields,
        span: Span,
    ) -> Reg {
        let dst = self.new_reg();
        self.emit(
            InstKind::Record {
                dst,
                ty,
                variant,
                fields,
            },
            span,
        );
        dst
    }

    /// The native type and variant a path to a native struct or variant
    /// names.
    pub(super) fn native_ctor(&self, res: Res) -> Option<(NativeTypeId, Option<Symbol>)> {
        match res {
            Res::Def(DefKind::NativeVariant(ty), def) => {
                Some((ty, Some(self.resolutions.defs.get(def).name)))
            }
            Res::Def(DefKind::NativeType(ty), _) => Some((ty, None)),
            _ => None,
        }
    }

    fn call(&mut self, callee: &Expr, args: &[Expr], span: Span) -> Reg {
        self.call_hinted(callee, args, span, None)
    }

    /// A call that is the initialiser of `let x: T = ...`, where `hint` is
    /// `T`: the call's type argument when it has none written and its callee
    /// may take one (a generic or native function, or one not known here).
    fn call_hinted(
        &mut self,
        callee: &Expr,
        args: &[Expr],
        span: Span,
        hint: Option<TypeArg>,
    ) -> Reg {
        // Calling a tuple constructor directly builds the value.
        if let ExprKind::Path(path) = &callee.kind
            && let Some(&Res::Def(DefKind::Struct | DefKind::Variant, ctor)) =
                self.resolutions.res.get(&path.id)
            && let Some(VariantData::Tuple(declared)) = self.ctor_shape(ctor)
        {
            if args.len() != declared.len() {
                let name = self.resolutions.defs.get(ctor).name;
                let message = format!(
                    "`{name}` has {} field(s) but {} value(s) were supplied",
                    declared.len(),
                    args.len()
                );
                return self.error(message, span);
            }
            let fields = args
                .iter()
                .zip(declared)
                .map(|(arg, field)| {
                    let ty = self.rt_type(&field.ty);
                    let value = self.expr_typed(arg, ty.as_ref());
                    self.checked(value, ty, arg.span)
                })
                .collect();
            let dst = self.new_reg();
            self.emit(InstKind::Adt { dst, ctor, fields }, span);
            return dst;
        }
        if let ExprKind::Path(path) = &callee.kind
            && let Some(&Res::Def(DefKind::NativeVariant(ty), def)) =
                self.resolutions.res.get(&path.id)
        {
            let variant = Some(self.resolutions.defs.get(def).name);
            let fields = RecordFields::Positional(self.exprs(args));
            return self.record(ty, variant, fields, span);
        }
        if let ExprKind::Path(path) = &callee.kind
            && let Some(&Res::TyParamAssoc(param, method)) = self.resolutions.res.get(&path.id)
        {
            let type_param = self
                .type_params
                .iter()
                .position(|&p| p == param)
                .expect("type param resolved but not in scope") as u32;
            let args = self.exprs(args);
            let dst = self.new_reg();
            self.emit(
                InstKind::TyParamCall {
                    dst,
                    type_param,
                    method,
                    args,
                },
                span,
            );
            return dst;
        }
        let mut type_args = match &callee.kind {
            ExprKind::Path(path) => {
                // The turbofish is normally on the last segment (`f::<T>` or
                // `Type::f::<T>`). For an associated call written Rust-style with
                // the turbofish on the type (`Type::<T>::f`), it sits on the
                // segment naming the type — the one before the function — so fall
                // back to that segment's arguments when the last has none.
                let args = path
                    .segments
                    .last()
                    .and_then(|segment| segment.args.as_ref())
                    .or_else(|| {
                        let n = path.segments.len();
                        (n >= 2)
                            .then(|| path.segments[n - 2].args.as_ref())
                            .flatten()
                    });
                args.map(|args| self.type_args(args)).unwrap_or_default()
            }
            _ => Vec::new(),
        };
        let static_fn = match &callee.kind {
            ExprKind::Path(path) => match self.resolutions.res.get(&path.id) {
                Some(&Res::Def(DefKind::Fn, def)) => Some(def),
                _ => None,
            },
            _ => None,
        };
        // A function that takes no type arguments is called without the
        // hint, which leaves it on the plain call path.
        if type_args.is_empty()
            && let Some(hint) = hint
            && static_fn.is_none_or(|def| self.may_take_type_args(def))
        {
            type_args.push(hint);
        }
        // Direct call to a statically-known function: emit the fused
        // `CallStatic` instead of materialising the function value (`Def`) and
        // calling it indirectly. The callee is named by `DefId`.
        if let Some(def) = static_fn {
            let params = self.param_types(def);
            let args = args
                .iter()
                .enumerate()
                .map(|(i, arg)| {
                    let ty = params.get(i).cloned().flatten();
                    self.expr_typed(arg, ty.as_ref())
                })
                .collect();
            let dst = self.new_reg();
            self.emit(
                InstKind::CallStatic {
                    dst,
                    def,
                    args,
                    type_args,
                },
                span,
            );
            return dst;
        }
        let callee = self.expr(callee);
        let args = self.exprs(args);
        let dst = self.new_reg();
        self.emit(
            InstKind::Call {
                dst,
                callee,
                args,
                type_args,
            },
            span,
        );
        dst
    }

    /// `[items]`, built as a list of `elem`s if that's written for it.
    /// `value` as a field of the written type `ty` holds it: checked, and
    /// converted where the check converts (an integer takes the field's
    /// width). The result is a register of its own, so a variable that
    /// `value` is keeps the value it had.
    fn checked(&mut self, value: Reg, ty: Option<RtType>, span: Span) -> Reg {
        let Some(ty) = ty else {
            return value;
        };
        let dst = self.new_reg();
        self.emit(InstKind::Copy { dst, src: value }, span);
        self.emit(
            InstKind::CheckType {
                value: dst,
                ty,
                coerce: false,
            },
            span,
        );
        dst
    }

    fn list(&mut self, literals: &[Expr], elem: Option<&RtType>, span: Span) -> Reg {
        let items: Vec<Reg> = literals
            .iter()
            .map(|item| self.expr_typed(item, elem))
            .collect();
        let elem = match elem {
            Some(elem) => LitElem::Written(elem.clone()),
            None if !items.is_empty() && literals.iter().all(is_int_literal) => LitElem::Ints,
            None => LitElem::Items,
        };
        let dst = self.new_reg();
        self.emit(InstKind::List { dst, items, elem }, span);
        dst
    }

    /// `expr`, where the type `ty` is written for it. A list literal is built
    /// as a list of `ty`'s elements, so `let xs: [u8] = [1, 2]` makes a
    /// `[u8]` rather than an `[i64]` the check then rejects. (The written
    /// type is still checked as usual.)
    pub(super) fn expr_typed(&mut self, expr: &Expr, ty: Option<&RtType>) -> Reg {
        match (&expr.kind, ty) {
            (ExprKind::List(items), Some(RtType::List(elem))) if **elem != RtType::Any => {
                self.list(items, Some(elem), expr.span)
            }
            _ => self.expr(expr),
        }
    }

    /// Whether a call of the function `def` can use type arguments: it or
    /// its `impl` has type parameters, or it is decorated, so that its name
    /// stands for whatever its decorator returns.
    fn may_take_type_args(&self, def: DefId) -> bool {
        match self.items.get(def) {
            Some(ItemRef::Fn {
                item,
                attrs,
                impl_generics,
                ..
            }) => {
                !item.generics.params.is_empty()
                    || impl_generics.is_some_and(|generics| !generics.params.is_empty())
                    || is_decorated(attrs)
            }
            Some(ItemRef::Const { .. } | ItemRef::Ctor { .. } | ItemRef::Enum { .. }) | None => {
                true
            }
        }
    }

    /// `expr`, the initialiser of a `let` whose written type is `ty`, with
    /// `hint` (that type as a type argument) passed to the call `expr` is:
    /// directly, in parentheses, or under `?`.
    fn expr_hinted(&mut self, expr: &Expr, ty: Option<&RtType>, hint: Option<TypeArg>) -> Reg {
        match &expr.kind {
            ExprKind::Paren(inner) => self.expr_hinted(inner, ty, hint),
            ExprKind::Try(inner) => {
                let value = self.expr_hinted(inner, None, hint);
                self.try_value(value, expr.span)
            }
            ExprKind::Call(callee, args) => self.call_hinted(callee, args, expr.span, hint),
            _ => self.expr_typed(expr, ty),
        }
    }

    /// The written types of the parameters of the function `def`, as far
    /// as a call can go by them: none for a decorated function, whose name
    /// stands for whatever its decorator returns.
    fn param_types(&self, def: DefId) -> Vec<Option<RtType>> {
        let Some(ItemRef::Fn { item, attrs, .. }) = self.items.get(def) else {
            return Vec::new();
        };
        if is_decorated(attrs) {
            return Vec::new();
        }
        item.decl
            .inputs
            .iter()
            .map(|param| self.rt_type(&param.ty))
            .collect()
    }

    fn type_arg_from_ty(&self, ty: &Ty) -> Option<TypeArg> {
        match self.type_arg(ty) {
            TypeArg::Named { def: None, .. } => None,
            arg => Some(arg),
        }
    }

    fn type_args(&self, args: &GenericArgs) -> Vec<TypeArg> {
        args.args.iter().map(|ty| self.type_arg(ty)).collect()
    }

    fn type_arg(&self, ty: &Ty) -> TypeArg {
        if matches!(ty.kind, TyKind::Record) {
            return TypeArg::Record;
        }
        if let TyKind::Path(path) = &ty.kind
            && let Some(&Res::Def(DefKind::TyParam, param)) = self.resolutions.res.get(&path.id)
            && let Some(index) = self.type_params.iter().position(|&p| p == param)
        {
            return TypeArg::Param(index as u32);
        }
        TypeArg::Named {
            name: crate::type_name(self.resolutions, ty),
            def: crate::type_def(self.resolutions, ty),
            ty: self.rt_type(ty).unwrap_or(RtType::Any),
        }
    }

    fn short_circuit(&mut self, op: BinOpKind, lhs: &Expr, rhs: &Expr, span: Span) -> Reg {
        let result = self.new_reg();
        let lhs = self.expr(lhs);
        self.emit(
            InstKind::Copy {
                dst: result,
                src: lhs,
            },
            span,
        );
        let (eval_rhs, join) = (self.new_block(), self.new_block());
        let (then, otherwise) = match op {
            BinOpKind::And => (eval_rhs, join),
            _ => (join, eval_rhs),
        };
        self.terminate(
            Terminator::Branch {
                cond: lhs,
                then,
                otherwise,
            },
            span,
        );
        self.switch_to(eval_rhs);
        let rhs = self.expr(rhs);
        self.emit(
            InstKind::Copy {
                dst: result,
                src: rhs,
            },
            span,
        );
        self.terminate(Terminator::Goto(join), span);
        self.switch_to(join);
        result
    }

    fn assign(&mut self, place: &Expr, value: &Expr, span: Span) -> Reg {
        let value = self.expr(value);
        self.assign_to(place, value, span);
        self.unit(span)
    }

    /// If `expr` is a path to an in-scope local, the register that holds it —
    /// the place an assignment can write into directly.
    pub(super) fn local_place(&self, expr: &Expr) -> Option<Reg> {
        if let ExprKind::Path(path) = &expr.kind
            && let Some(Res::Local(binding)) = self.resolutions.res.get(&path.id).copied()
            && let Some(&reg) = self.locals.get(&binding)
        {
            Some(reg)
        } else {
            None
        }
    }

    /// Stores `value` in `place`: a local variable, a field of a place, or
    /// an element of a list or bytes.
    fn assign_to(&mut self, place: &Expr, value: Reg, span: Span) {
        match &place.kind {
            ExprKind::Path(path) => match self.resolutions.res.get(&path.id) {
                Some(Res::Local(binding)) if self.locals.contains_key(binding) => {
                    let dst = self.locals[binding];
                    self.emit(InstKind::Copy { dst, src: value }, span);
                }
                _ => {
                    self.error("only local variables can be assigned to", place.span);
                }
            },
            // Structs are values: update a copy and store that back. When the
            // receiver is a local, write in place (dst == base) so the VM can
            // mutate its `Arc<Adt>` without copying the whole struct; otherwise
            // (nested fields, temporaries) build a modified copy and store it
            // back through `assign_to`.
            ExprKind::Field(base, field) => {
                let field = field.name;
                if let Some(local) = self.local_place(base) {
                    self.emit(
                        InstKind::SetField {
                            dst: local,
                            base: local,
                            field,
                            value,
                            slot: FieldSlot::default(),
                        },
                        span,
                    );
                } else {
                    let current = self.expr(base);
                    let dst = self.new_reg();
                    self.emit(
                        InstKind::SetField {
                            dst,
                            base: current,
                            field,
                            value,
                            slot: FieldSlot::default(),
                        },
                        span,
                    );
                    self.assign_to(base, dst, span);
                }
            }
            // Lists and bytes are shared, so they change in place.
            ExprKind::Index(base, index) => {
                let base = self.expr(base);
                let index = self.expr(index);
                self.emit(InstKind::SetIndex { base, index, value }, span);
            }
            ExprKind::Paren(inner) => self.assign_to(inner, value, span),
            _ => {
                self.error("this cannot be assigned to", place.span);
            }
        }
    }

    /// `Path { field: value, ... }`. The values are evaluated in the order
    /// written, checked against the fields' types and stored in declaration
    /// order.
    fn struct_literal(&mut self, literal: &StructExpr, span: Span) -> Reg {
        let ctor = match self.resolutions.res.get(&literal.path.id) {
            Some(&Res::Def(DefKind::Struct | DefKind::Variant, ctor)) => ctor,
            Some(&res @ Res::Def(DefKind::NativeType(_) | DefKind::NativeVariant(_), _)) => {
                let (ty, variant) = self.native_ctor(res).expect("matched a native ctor");
                let fields = literal
                    .fields
                    .iter()
                    .map(|field| (field.ident.name, self.expr(&field.expr)))
                    .collect();
                return self.record(ty, variant, RecordFields::Named(fields), span);
            }
            Some(Res::Err) | None => return self.error("unresolved struct", span),
            Some(other) => {
                let message = format!("expected a struct, found a {}", other.descr());
                return self.error(message, span);
            }
        };
        let Some(VariantData::Struct(declared)) = self.ctor_shape(ctor) else {
            return self.error("this has no named fields; use `Name(...)`", span);
        };
        let mut values: Vec<Option<Reg>> = vec![None; declared.len()];
        for field in &literal.fields {
            let name = field.ident.name;
            let Some(index) = declared
                .iter()
                .position(|d| d.ident.map(|i| i.name) == Some(name))
            else {
                return self.error(format!("no field `{name}` in this struct"), field.span);
            };
            if values[index].is_some() {
                let message = format!("field `{name}` specified more than once");
                return self.error(message, field.span);
            }
            let ty = self.rt_type(&declared[index].ty);
            let value = self.expr_typed(&field.expr, ty.as_ref());
            values[index] = Some(self.checked(value, ty, field.span));
        }
        let missing: Vec<_> = declared
            .iter()
            .zip(&values)
            .filter(|(_, value)| value.is_none())
            .filter_map(|(field, _)| field.ident.map(|ident| format!("`{ident}`")))
            .collect();
        if !missing.is_empty() {
            return self.error(format!("missing field(s) {}", missing.join(", ")), span);
        }
        let fields = values.into_iter().flatten().collect();
        let dst = self.new_reg();
        self.emit(InstKind::Adt { dst, ctor, fields }, span);
        dst
    }

    /// `value?`: the unwrap variant's inner value, or else return the
    /// value itself. Uses `#[try(unwrap = V)]` on the enum at runtime.
    fn try_(&mut self, inner: &Expr, span: Span) -> Reg {
        let value = self.expr(inner);
        self.try_value(value, span)
    }

    /// `?` applied to the value in `value`.
    fn try_value(&mut self, value: Reg, span: Span) -> Reg {
        let is = self.new_reg();
        let result = self.new_reg();
        let (unwrap, early_return) = (self.new_block(), self.new_block());
        self.emit(
            InstKind::IsTryUnwrap {
                dst: is,
                inner: result,
                value,
            },
            span,
        );
        self.terminate(
            Terminator::Branch {
                cond: is,
                then: unwrap,
                otherwise: early_return,
            },
            span,
        );
        self.switch_to(early_return);
        self.terminate(Terminator::TryReturn(value), span);
        let join = self.new_block();
        self.switch_to(unwrap);
        self.terminate(Terminator::Goto(join), span);
        self.switch_to(join);
        result
    }

    pub(super) fn block_value(&mut self, block: &AstBlock) -> Reg {
        self.block_value_typed(block, None)
    }

    /// A block whose value has the written type `ty`, which a list literal
    /// as its last expression is built as.
    pub(super) fn block_value_typed(&mut self, block: &AstBlock, ty: Option<&RtType>) -> Reg {
        let saved_locals = self.locals.clone();
        let mut value = None;
        for (i, stmt) in block.stmts.iter().enumerate() {
            let is_tail = i + 1 == block.stmts.len();
            match &stmt.kind {
                StmtKind::Let(local) => self.local(local),
                StmtKind::Expr(expr) => {
                    let reg = if is_tail {
                        self.expr_typed(expr, ty)
                    } else {
                        self.expr(expr)
                    };
                    if is_tail {
                        value = Some(reg);
                    }
                }
                StmtKind::Semi(expr) => {
                    self.expr(expr);
                }
                // Items are lowered on their own, when used.
                StmtKind::Item(_) | StmtKind::Empty => {}
            }
        }
        self.locals = saved_locals;
        value.unwrap_or_else(|| self.unit(block.span))
    }

    fn local(&mut self, local: &Local) {
        let try_bind = self.is_try_bind(local);
        let hint = local.ty.as_ref().and_then(|ty| self.type_arg_from_ty(ty));
        let init_expr = if try_bind {
            local.init.as_deref().and_then(|e| match &e.kind {
                ExprKind::Try(inner) => Some(inner.as_ref()),
                _ => None,
            })
        } else {
            None
        };
        let init = if let Some(inner) = init_expr {
            self.expr_hinted(inner, None, hint)
        } else {
            match (local.init.as_deref(), &local.ty) {
                (Some(init), Some(ty)) => {
                    let ty = self.rt_type(ty);
                    self.expr_hinted(init, ty.as_ref(), hint)
                }
                (init, _) => self.expr_or_unit(init, local.span),
            }
        };
        if let (Some(ty), Some(_)) = (&local.ty, &local.init) {
            self.check_type(init, ty, local.span);
        }
        let value = self.new_reg();
        self.emit(
            InstKind::Copy {
                dst: value,
                src: init,
            },
            local.span,
        );
        if let Some(ty) = &local.ty {
            self.record_binding_type(&local.pat, ty);
        }
        if try_bind {
            self.bind_try(&local.pat, value);
        } else {
            self.bind_irrefutable(&local.pat, value);
        }
    }

    /// Whether `local` is `let Variant(..) = expr?;` where `Variant` belongs
    /// to an enum `?` applies to (one marked `#[try]`): the pattern is then
    /// matched against `expr` itself, and a value it doesn't match is
    /// returned early. Any other pattern binds the value `expr?` unwraps.
    fn is_try_bind(&self, local: &Local) -> bool {
        let is_try = local
            .init
            .as_deref()
            .is_some_and(|e| matches!(e.kind, ExprKind::Try(_)));
        is_try && self.is_try_variant_pat(&local.pat)
    }

    /// Whether the head of `pat` is a variant of an enum marked `#[try]`.
    fn is_try_variant_pat(&self, pat: &Pat) -> bool {
        let id = match &pat.kind {
            PatKind::Paren(inner) => return self.is_try_variant_pat(inner),
            PatKind::Ident(_) => pat.id,
            PatKind::Path(path) | PatKind::TupleStruct(path, _) | PatKind::Struct { path, .. } => {
                path.id
            }
            PatKind::Wild
            | PatKind::Lit(_)
            | PatKind::Tuple(_)
            | PatKind::List(..)
            | PatKind::Err => return false,
        };
        let Some(&Res::Def(DefKind::Variant, variant)) = self.resolutions.res.get(&id) else {
            return false;
        };
        let Some(enum_def) = self.resolutions.defs.get(variant).parent else {
            return false;
        };
        let Some(ItemRef::Enum { attrs }) = self.items.get(enum_def) else {
            return false;
        };
        attrs.iter().any(|attr| {
            attr.meta
                .path
                .as_ident()
                .is_some_and(|ident| ident.name.as_str() == "try")
        })
    }

    /// Lowers `cond` and branches to `then`/`otherwise`. A comparison is folded
    /// into a `BranchCmp` terminator — no intermediate boolean register — while
    /// anything else lowers to a boolean value and a plain `Branch`.
    fn branch_on(&mut self, cond: &Expr, then: BlockId, otherwise: BlockId, span: Span) {
        if let ExprKind::Binary(op, lhs, rhs) = &cond.kind
            && matches!(
                op.kind,
                BinOpKind::Eq
                    | BinOpKind::Ne
                    | BinOpKind::Lt
                    | BinOpKind::Le
                    | BinOpKind::Gt
                    | BinOpKind::Ge
            )
        {
            let lhs = self.expr(lhs);
            let rhs = self.expr(rhs);
            self.terminate(
                Terminator::BranchCmp {
                    lhs,
                    op: op.kind,
                    rhs,
                    then,
                    otherwise,
                },
                span,
            );
        } else {
            let cond = self.expr(cond);
            self.terminate(
                Terminator::Branch {
                    cond,
                    then,
                    otherwise,
                },
                span,
            );
        }
    }

    fn if_(&mut self, cond: &Expr, then: &AstBlock, otherwise: Option<&Expr>, span: Span) -> Reg {
        let result = self.new_reg();
        let (then_block, else_block, join) = (self.new_block(), self.new_block(), self.new_block());
        self.branch_on(cond, then_block, else_block, span);
        self.switch_to(then_block);
        let value = self.block_value(then);
        self.emit(
            InstKind::Copy {
                dst: result,
                src: value,
            },
            span,
        );
        self.terminate(Terminator::Goto(join), span);
        self.switch_to(else_block);
        let value = self.expr_or_unit(otherwise, span);
        self.emit(
            InstKind::Copy {
                dst: result,
                src: value,
            },
            span,
        );
        self.terminate(Terminator::Goto(join), span);
        self.switch_to(join);
        result
    }

    fn match_(&mut self, scrutinee: &Expr, arms: &[Arm], span: Span) -> Reg {
        let value = self.expr(scrutinee);
        let result = self.new_reg();
        let join = self.new_block();
        for arm in arms {
            let next_arm = self.new_block();
            let saved_locals = self.locals.clone();
            self.pat(&arm.pat, value, next_arm);
            let body = self.expr(&arm.body);
            self.emit(
                InstKind::Copy {
                    dst: result,
                    src: body,
                },
                arm.span,
            );
            self.terminate(Terminator::Goto(join), arm.span);
            self.locals = saved_locals;
            self.switch_to(next_arm);
        }
        self.terminate(Terminator::NoMatch, span);
        self.switch_to(join);
        result
    }

    fn for_(&mut self, pat: &Pat, iterable: &Expr, body: &AstBlock, span: Span) -> Reg {
        let iterable = self.expr(iterable);
        let iter = self.new_reg();
        self.emit(
            InstKind::IterStart {
                dst: iter,
                iterable,
            },
            span,
        );
        let (head, body_block, exit) = (self.new_block(), self.new_block(), self.new_block());
        self.terminate(Terminator::Goto(head), span);
        self.switch_to(head);
        let item = self.new_reg();
        self.terminate(
            Terminator::Next {
                iter,
                item,
                body: body_block,
                done: exit,
            },
            span,
        );
        self.switch_to(body_block);
        let saved_locals = self.locals.clone();
        self.bind_irrefutable(pat, item);
        self.loop_body(body, head, exit, span);
        self.locals = saved_locals;
        self.switch_to(exit);
        self.unit(span)
    }

    fn while_(&mut self, cond: &Expr, body: &AstBlock, span: Span) -> Reg {
        let (head, body_block, exit) = (self.new_block(), self.new_block(), self.new_block());
        self.terminate(Terminator::Goto(head), span);
        self.switch_to(head);
        self.branch_on(cond, body_block, exit, span);
        self.switch_to(body_block);
        self.loop_body(body, head, exit, span);
        self.switch_to(exit);
        self.unit(span)
    }

    fn loop_(&mut self, body: &AstBlock, span: Span) -> Reg {
        let (head, exit) = (self.new_block(), self.new_block());
        self.terminate(Terminator::Goto(head), span);
        self.switch_to(head);
        let result = self.loop_body(body, head, exit, span);
        self.switch_to(exit);
        result
    }

    /// Lowers a loop body that continues at `head` and breaks to `exit`,
    /// returning the register `break value` writes to.
    fn loop_body(&mut self, body: &AstBlock, head: BlockId, exit: BlockId, span: Span) -> Reg {
        let result = self.unit(span);
        self.loops.push(LoopScope {
            break_to: exit,
            continue_to: head,
            result,
        });
        self.block_value(body);
        self.loops.pop();
        self.terminate(Terminator::Goto(head), span);
        result
    }

    /// A closure becomes a separate function whose first registers hold the
    /// values of the enclosing locals it uses, captured when it is created.
    fn closure(&mut self, closure: &Closure, span: Span) -> Reg {
        let captured: Vec<NodeId> = captures(closure, self.resolutions)
            .into_iter()
            .filter(|binding| self.locals.contains_key(binding))
            .collect();

        let index = self.closures.len() as u32;
        let name = format!("{}::closure#{index}", self.name);
        let mut inner = Lowerer::new(self.program, self.items, self.module, name);
        inner.type_params = self.type_params.clone();
        inner.type_param_names = self.type_param_names.clone();
        if let xur_ast::FnRetTy::Ty(ty) = &closure.decl.output {
            inner.ret_ty = inner.rt_type(ty);
        }
        for &binding in &captured {
            let reg = inner.new_reg();
            inner.locals.insert(binding, reg);
            let ty = self.local_types.get(&binding).cloned();
            if let Some(ty) = &ty {
                // A closure nested in this one that captures it again.
                inner.local_types.insert(binding, ty.clone());
            }
            inner.capture_types.push(ty);
        }
        inner.params(&closure.decl.inputs);
        let value = inner.expr(&closure.body);
        inner.terminate(Terminator::Return(value), closure.body.span);
        let params = closure.decl.inputs.len() as u32;
        let function = inner.finish(captured.len() as u32, params, span);
        self.closures.push(Arc::new(function));
        let captures = captured
            .iter()
            .map(|binding| self.locals[binding])
            .collect();
        let dst = self.new_reg();
        self.emit(
            InstKind::Closure {
                dst,
                function: index,
                captures,
            },
            span,
        );
        dst
    }
}

/// The local variables a closure uses but doesn't bind itself, in order of
/// first use.
fn captures(closure: &Closure, resolutions: &xur_resolve::Resolutions) -> Vec<NodeId> {
    struct Uses<'r> {
        resolutions: &'r xur_resolve::Resolutions,
        bound: HashSet<NodeId>,
        used: Vec<NodeId>,
    }
    impl<'ast> Visitor<'ast> for Uses<'_> {
        fn visit_path(&mut self, path: &'ast Path) {
            if let Some(&Res::Local(binding)) = self.resolutions.res.get(&path.id)
                && !self.used.contains(&binding)
            {
                self.used.push(binding);
            }
            visit::walk_path(self, path);
        }

        fn visit_pat(&mut self, pat: &'ast Pat) {
            if let PatKind::Ident(_) = pat.kind
                && self.resolutions.res.get(&pat.id) == Some(&Res::Local(pat.id))
            {
                self.bound.insert(pat.id);
            }
            visit::walk_pat(self, pat);
        }
    }
    let mut uses = Uses {
        resolutions,
        bound: HashSet::new(),
        used: Vec::new(),
    };
    uses.visit_fn_decl(&closure.decl);
    uses.visit_expr(&closure.body);
    uses.used.retain(|binding| !uses.bound.contains(binding));
    uses.used
}

/// Whether `attrs` has a `#[decorate(..)]`.
fn is_decorated(attrs: &[Attribute]) -> bool {
    attrs.iter().any(|attr| {
        let segments = &attr.meta.path.segments;
        segments.len() == 1 && segments[0].ident.name.as_str() == "decorate"
    })
}

/// An integer literal, `5` or `-5`.
fn is_int_literal(expr: &Expr) -> bool {
    match &expr.kind {
        ExprKind::Lit(lit) => matches!(lit.kind, LitKind::Int(_)),
        ExprKind::Unary(UnOp::Neg, operand) => is_int_literal(operand),
        _ => false,
    }
}
