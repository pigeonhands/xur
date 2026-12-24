//! Lowering resolved syntax to bytecode, one function at a time.
//!
//! Functions are lowered on demand, the first time they are called, so a
//! program only pays for the code it runs and modules imported at runtime
//! need no up-front work.

mod counters;
mod expr;
mod known_type;
mod operands;
mod pat;
mod place;
mod program;

pub use program::{LoweredProgram, lower_program};

use std::collections::{HashMap, HashSet};
use std::rc::Rc;
use std::sync::Arc;

use xur_ast::{Block as AstBlock, Expr, FnRetTy, LitKind, NodeId, Param, Ty, TyKind};
use xur_errors::Diag;
use xur_resolve::{DefId, DefKind, ModuleIdx, Namespace, Program, Res, Resolutions};
use xur_span::{Span, Symbol};

use crate::ir::{
    Block, BlockId, Constant, Decorator, DefRef, Function, Inst, InstKind, Reg, RtType, Terminator,
};
use xur_resolve::{ItemIndex, ItemRef};

/// Lowers the function or constant `def`, or returns `None` if `def` is
/// neither. A constant lowers to a function without parameters that
/// computes its value.
///
/// The diagnostics are the mistakes lowering found (a struct literal
/// missing a field, `break` outside a loop, ...), closures included. The
/// function is whole even so: the code of each mistake raises its message
/// as an error if it is run.
pub fn lower(program: &Program, items: &ItemIndex, def: DefId) -> Option<(Function, Vec<Diag>)> {
    let resolutions = program.resolutions();
    let name = resolutions.def_path(def);
    match items.get(def)? {
        ItemRef::Fn {
            item,
            module,
            impl_generics,
            ..
        } => {
            let mut lowerer = Lowerer::new(program, items, module, name);
            let impl_type_param_count = if let Some(generics) = impl_generics {
                for param in &generics.params {
                    lowerer
                        .type_params
                        .push(type_param_def(resolutions, param.id));
                    lowerer.type_param_names.push(param.ident.name);
                    lowerer.type_param_required.push(param.required);
                }
                generics.params.len() as u32
            } else {
                0
            };
            lowerer.impl_type_param_count = impl_type_param_count;
            for param in &item.generics.params {
                lowerer
                    .type_params
                    .push(type_param_def(resolutions, param.id));
                lowerer.type_param_names.push(param.ident.name);
                lowerer.type_param_required.push(param.required);
            }
            if let FnRetTy::Ty(ty) = &item.decl.output {
                lowerer.ret_ty = lowerer.rt_type(ty);
            }
            lowerer.params(&item.decl.inputs);
            lowerer.counters = Rc::new(counters::untyped_counters(&item.body, resolutions));
            let value = lowerer.block(&item.body);
            lowerer.ret(value, item.body.span);
            let params = item.decl.inputs.len() as u32;
            let decorators = decorators_of(resolutions, items, module, def);
            let (mut func, diags) = lowerer.finish(0, params, item.body.span);
            func.decorators = decorators;
            Some((func, diags))
        }
        ItemRef::Const { item, module } => {
            let mut lowerer = Lowerer::new(program, items, module, name);
            let ty = item.ty.as_ref().and_then(|ty| lowerer.rt_type(ty));
            let value = lowerer.expr_typed(&item.expr, ty.as_ref());
            lowerer.terminate(Terminator::Return(value), item.expr.span);
            Some(lowerer.finish(0, 0, item.expr.span))
        }
        ItemRef::Ctor { .. } | ItemRef::Enum { .. } => None,
    }
}

/// A block under construction.
struct BlockData {
    insts: Vec<Inst>,
    term: Option<(Terminator, Span)>,
}

/// Where `break` and `continue` go in the innermost loop.
struct LoopScope {
    break_to: BlockId,
    continue_to: BlockId,
    /// Where `break value` puts the loop's value.
    result: Reg,
}

struct Lowerer<'a> {
    /// The type of each local binding that has one written (on its `let` or
    /// parameter), or whose first value is a number of a type the source
    /// tells, by binding; a closure records the types of those it captures.
    local_types: HashMap<NodeId, RtType>,
    /// The local bindings that may change type, as `let x: _` says.
    dynamic_locals: HashSet<NodeId>,
    /// The local bindings declared without a value, `let x;`.
    unset_locals: HashSet<NodeId>,
    /// The type of the first value of each local binding without a written
    /// one, where that is a string or a bool the source tells.
    first_types: HashMap<NodeId, RtType>,
    /// The variables that only ever hold untyped integers.
    counters: Rc<HashSet<NodeId>>,
    /// Whether the file says `#![dynamic_typing]`.
    has_dynamic_typing: bool,
    /// For a closure body, the declared types of its captures, in order.
    capture_types: Vec<Option<RtType>>,
    /// The function's path, e.g. `mymod::f`; a closure's is its parent's
    /// followed by `::closure#<index>`.
    name: String,
    program: &'a Program,
    resolutions: &'a Resolutions,
    items: &'a ItemIndex,
    module: ModuleIdx,
    blocks: Vec<BlockData>,
    current: BlockId,
    registers: u32,
    /// The register of each local variable, by its binding pattern.
    locals: HashMap<NodeId, Reg>,
    loops: Vec<LoopScope>,
    impl_type_param_count: u32,
    /// The definitions of the function's type parameters, in order.
    type_params: Vec<DefId>,
    type_param_names: Vec<Symbol>,
    type_param_required: Vec<bool>,
    closures: Vec<Arc<Function>>,
    /// For each parameter, which type param index it uses.
    param_type_params: Vec<Option<u32>>,
    param_names: Vec<Option<Symbol>>,
    param_types: Vec<Option<RtType>>,
    /// The declared return type, checked on return.
    ret_ty: Option<RtType>,
    /// The mistakes found so far, in this function and its closures.
    diags: Vec<Diag>,
}

impl<'a> Lowerer<'a> {
    fn new(program: &'a Program, items: &'a ItemIndex, module: ModuleIdx, name: String) -> Self {
        let resolutions = program.resolutions();
        let mut lowerer = Self {
            name,
            program,
            resolutions,
            items,
            module,
            blocks: Vec::new(),
            current: BlockId(0),
            registers: 0,
            locals: HashMap::new(),
            loops: Vec::new(),
            impl_type_param_count: 0,
            type_params: Vec::new(),
            type_param_names: Vec::new(),
            type_param_required: Vec::new(),
            closures: Vec::new(),
            param_type_params: Vec::new(),
            param_names: Vec::new(),
            param_types: Vec::new(),
            local_types: HashMap::new(),
            dynamic_locals: HashSet::new(),
            unset_locals: HashSet::new(),
            first_types: HashMap::new(),
            counters: Rc::default(),
            has_dynamic_typing: resolutions.has_dynamic_typing(resolutions.module_def(module)),
            capture_types: Vec::new(),
            ret_ty: None,
            diags: Vec::new(),
        };
        lowerer.current = lowerer.new_block();
        lowerer
    }

    /// The finished function, and what lowering found wrong with it.
    fn finish(self, captures: u32, params: u32, span: Span) -> (Function, Vec<Diag>) {
        let blocks: Vec<Block> = self
            .blocks
            .into_iter()
            .map(|block| {
                let (term, term_span) = block.term.unwrap_or((Terminator::Unreachable, span));
                Block {
                    insts: block.insts,
                    term,
                    term_span,
                }
            })
            .collect();
        let assigns_captures = blocks.iter().any(|block: &Block| {
            let written = block
                .insts
                .iter()
                .flat_map(|inst| inst.kind.defined())
                .chain(block.term.defined());
            written.into_iter().any(|reg| reg.0 < captures)
        });
        let function = Function {
            name: self.name,
            module: self.module,
            captures,
            params,
            registers: self.registers,
            impl_type_param_count: self.impl_type_param_count,
            type_params: self.type_param_names,
            type_param_required: self.type_param_required,
            param_type_params: self.param_type_params,
            param_names: self.param_names,
            param_types: self.param_types,
            capture_types: self.capture_types,
            assigns_captures,
            ret_type: self.ret_ty,
            decorators: Vec::new(),
            blocks,
            closures: self.closures,
            span,
        };
        (function, self.diags)
    }

    /// Binds the parameters, which arrive in the registers after any
    /// captures, checking those whose type is written.
    fn params(&mut self, params: &[Param]) {
        let registers: Vec<_> = params.iter().map(|_| self.new_reg()).collect();
        for (param, reg) in params.iter().zip(registers) {
            self.param_type_params
                .push(self.type_param_index(&param.ty));
            let name = match &param.pat.kind {
                xur_ast::PatKind::Ident(ident) => Some(ident.name),
                _ => None,
            };
            self.param_names.push(name);
            self.param_types.push(self.rt_type(&param.ty));
            self.record_binding_type(&param.pat, &param.ty);
            self.check_type(reg, &param.ty, param.span);
            self.bind_irrefutable(&param.pat, reg);
        }
    }

    /// Remembers `ty` as the declared type of the variable `pat` binds, for
    /// what is assigned to it and for a closure that captures it. A tuple
    /// pattern gives each of its variables the type in its place.
    fn record_binding_type(&mut self, pat: &xur_ast::Pat, ty: &Ty) {
        if let TyKind::Paren(inner) = &ty.kind {
            return self.record_binding_type(pat, inner);
        }
        if let (xur_ast::PatKind::Tuple(pats), TyKind::Tuple(types)) = (&pat.kind, &ty.kind)
            && pats.len() == types.len()
        {
            for (pat, ty) in pats.iter().zip(types) {
                self.record_binding_type(pat, ty);
            }
            return;
        }
        let Some(binding) = self.binding_of(pat) else {
            return;
        };
        if ty.is_written_placeholder() {
            self.dynamic_locals.insert(binding);
        } else if let Some(ty) = self.rt_type(ty).filter(|ty| *ty != RtType::Any) {
            self.local_types.insert(binding, ty);
        }
    }

    /// The variable `pat` binds, when it is a plain name.
    fn binding_of(&self, pat: &xur_ast::Pat) -> Option<NodeId> {
        match (&pat.kind, self.resolutions.resolution_of(pat.id)) {
            (xur_ast::PatKind::Ident(_), Some(Res::Local(binding))) if binding == pat.id => {
                Some(binding)
            }
            _ => None,
        }
    }

    /// Whether the variable `binding` may change type.
    fn is_dynamic(&self, binding: NodeId) -> bool {
        self.has_dynamic_typing || self.dynamic_locals.contains(&binding)
    }

    /// If `ty` is a bare type parameter, returns its index.
    fn type_param_index(&self, ty: &Ty) -> Option<u32> {
        if let TyKind::Path(path) = &ty.kind
            && let Some(Res::Def(DefKind::TyParam, param)) = self.resolutions.resolution_of(path.id)
        {
            self.type_params
                .iter()
                .position(|&p| p == param)
                .map(|i| i as u32)
        } else {
            None
        }
    }

    /// Returns `value`, checking it against the declared return type.
    fn ret(&mut self, value: Reg, span: Span) {
        if let Some(ty) = self.ret_ty.clone() {
            self.emit(
                InstKind::CheckType {
                    value,
                    ty,
                    coerce: false,
                },
                span,
            );
        }
        self.terminate(Terminator::Return(value), span);
    }

    /// Checks at runtime that `value` has the type `ty`, if `ty` is written
    /// and concrete. No coercion — use `check_type_coerce` for `as`.
    fn check_type(&mut self, value: Reg, ty: &Ty, span: Span) {
        if let Some(ty) = self.rt_type(ty) {
            self.emit(
                InstKind::CheckType {
                    value,
                    ty,
                    coerce: false,
                },
                span,
            );
        }
    }

    /// `value` as the declared type `ty` of the variable it is about to be
    /// stored in, checked and converted. A check converts the register it is
    /// given, so another variable's value is copied to a new one first.
    fn converted(&mut self, value: Reg, ty: RtType, span: Span) -> Reg {
        let value = if self.locals.values().any(|&local| local == value) {
            let copy = self.new_reg();
            self.emit(
                InstKind::Copy {
                    dst: copy,
                    src: value,
                },
                span,
            );
            copy
        } else {
            value
        };
        self.emit(
            InstKind::CheckType {
                value,
                ty,
                coerce: false,
            },
            span,
        );
        value
    }

    /// Checks and coerces `value` to `ty` (the `as` operator).
    fn check_type_coerce(&mut self, value: Reg, ty: &Ty, span: Span) {
        if let Some(ty) = self.rt_type(ty) {
            self.emit(
                InstKind::CheckType {
                    value,
                    ty,
                    coerce: true,
                },
                span,
            );
        }
    }

    /// The runtime check for a written type, or `None` if nothing about
    /// it can be checked.
    fn rt_type(&self, ty: &Ty) -> Option<RtType> {
        crate::types::rt_type(self.resolutions, ty)
    }

    fn new_reg(&mut self) -> Reg {
        let reg = Reg(self.registers);
        self.registers += 1;
        reg
    }

    fn new_block(&mut self) -> BlockId {
        let id = BlockId(self.blocks.len() as u32);
        self.blocks.push(BlockData {
            insts: Vec::new(),
            term: None,
        });
        id
    }

    fn switch_to(&mut self, block: BlockId) {
        self.current = block;
    }

    fn emit(&mut self, kind: InstKind, span: Span) {
        self.blocks[self.current.0 as usize]
            .insts
            .push(Inst { kind, span });
    }

    /// Ends the current block. Code lowered after a `return`, `break` or
    /// `continue` goes into a fresh block that nothing jumps to.
    fn terminate(&mut self, term: Terminator, span: Span) {
        let block = &mut self.blocks[self.current.0 as usize];
        if block.term.is_none() {
            block.term = Some((term, span));
        }
    }

    /// Ends the current block and continues in a new, unreachable one.
    fn diverge(&mut self, term: Terminator, span: Span) {
        self.terminate(term, span);
        let dead = self.new_block();
        self.switch_to(dead);
    }

    fn constant(&mut self, value: Constant, span: Span) -> Reg {
        let dst = self.new_reg();
        self.emit(InstKind::Const { dst, value }, span);
        dst
    }

    fn unit(&mut self, span: Span) -> Reg {
        self.constant(Constant::Unit, span)
    }

    /// Reports a mistake in the code at `span`. The code still lowers: it
    /// raises `message` if it is run.
    fn error(&mut self, message: impl Into<String>, span: Span) -> Reg {
        let message = message.into();
        self.diags.push(Diag::error(message.clone(), span));
        self.already_reported(message, span)
    }

    /// Lowers code that an earlier phase reported as wrong (it didn't parse,
    /// or names something that doesn't exist) to an instruction that raises
    /// `message`, without reporting it again.
    fn already_reported(&mut self, message: impl Into<String>, span: Span) -> Reg {
        self.emit(
            InstKind::Error {
                message: message.into(),
            },
            span,
        );
        self.unit(span)
    }

    /// Lowers a block, returning the register holding its value.
    fn block(&mut self, block: &AstBlock) -> Reg {
        let ty = self.ret_ty.clone();
        self.block_value_typed(block, ty.as_ref())
    }

    fn expr_or_unit(&mut self, expr: Option<&Expr>, span: Span) -> Reg {
        match expr {
            Some(expr) => self.expr(expr),
            None => self.unit(span),
        }
    }
}

/// The definition of the type parameter declared by `param`.
fn type_param_def(resolutions: &Resolutions, param: NodeId) -> DefId {
    resolutions
        .def_of_node(param)
        .expect("a type parameter is a definition")
}

/// The decorators of the function `def`, written in `module`: those whose
/// path names a function there.
fn decorators_of(
    resolutions: &Resolutions,
    items: &ItemIndex,
    module: ModuleIdx,
    def: DefId,
) -> Vec<Decorator> {
    let module_def = resolutions.module_def(module);
    items
        .builtin_attrs(def)
        .decorators()
        .iter()
        .filter_map(|decorator| {
            let def = resolve_path_in_module(resolutions, module_def, &decorator.path)?;
            let args = decorator
                .arguments
                .iter()
                .filter_map(lit_to_constant)
                .collect();
            Some(Decorator { def, args })
        })
        .collect()
}

fn resolve_path_in_module(
    resolutions: &Resolutions,
    module_def: DefId,
    segments: &[Symbol],
) -> Option<DefRef> {
    if let [name] = *segments {
        let res = resolutions.lookup(module_def, Namespace::Value, name)?;
        return res_to_def_ref(res);
    }
    // Multi-segment: resolve the first as a module, then walk.
    let mut scope = module_def;
    for (i, &name) in segments.iter().enumerate() {
        let is_last = i + 1 == segments.len();
        if is_last {
            let res = resolutions.lookup(scope, Namespace::Value, name)?;
            return res_to_def_ref(res);
        }
        let res = resolutions
            .lookup(scope, Namespace::Value, name)
            .or_else(|| resolutions.lookup(scope, Namespace::Type, name))?;
        match res {
            Res::Def(DefKind::Mod, def) => scope = def,
            Res::Def(DefKind::Enum, def) => scope = def,
            _ => return None,
        }
    }
    None
}

fn res_to_def_ref(res: Res) -> Option<DefRef> {
    match res {
        Res::Def(DefKind::Fn, def) => Some(DefRef::Fn(def)),
        Res::Def(DefKind::NativeFn(id), _) => Some(DefRef::Native(id)),
        Res::Def(DefKind::Const, def) => Some(DefRef::Const(def)),
        _ => None,
    }
}

fn lit_to_constant(lit: &xur_ast::Lit) -> Option<Constant> {
    match &lit.kind {
        LitKind::Bool(b) => Some(Constant::Bool(*b)),
        LitKind::Int(i) => Constant::int(*i),
        LitKind::Float(digits) => digits.parse().ok().map(Constant::Float),
        LitKind::Str(s) => Some(Constant::Str((**s).into())),
        _ => None,
    }
}
