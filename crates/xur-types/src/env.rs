//! What checking every body needs: the program, its native signatures, and
//! indexes of generics, `impl` blocks and bodies built once up front.

use std::cell::{OnceCell, RefCell};
use std::collections::{HashMap, HashSet};
use std::rc::Rc;

use xur_ast::visit::{self, Visitor};
use xur_ast::{ConstItem, Fn, Generics, Impl, Item, ItemKind, PatKind};
use xur_resolve::{DefId, DefKind, ItemIndex, NativeFnId, NativeTypeId, Program, Resolutions};
use xur_span::SpecialIdent;

use crate::TypeckResults;
use crate::signatures::{NativeSignature, NativeSignatures};
use crate::ty::Ty;

/// A generic parameter of a struct, enum, function or `impl`.
#[derive(Debug, Clone, Copy)]
pub(crate) struct GenericParam<'p> {
    pub def: DefId,
    /// `E = str`: used when no argument is written.
    pub default: Option<&'p xur_ast::Ty>,
}

/// A body to infer: a function's or a constant's.
#[derive(Clone, Copy)]
pub(crate) enum Body<'p> {
    Fn {
        def: DefId,
        item: &'p Fn,
        imp: Option<&'p Impl>,
    },
    Const {
        def: DefId,
        item: &'p ConstItem,
    },
}

impl Body<'_> {
    pub fn def(self) -> DefId {
        match self {
            Body::Fn { def, .. } | Body::Const { def, .. } => def,
        }
    }
}

/// A function's signature, with its own and its `impl`'s type parameters
/// left as [`Ty::Param`].
#[derive(Debug, Clone)]
pub(crate) struct PolySig {
    /// The `impl`'s parameters, then the function's own.
    pub impl_params: Vec<DefId>,
    pub fn_params: Vec<DefId>,
    pub params: Vec<Ty>,
    pub param_names: Vec<String>,
    pub ret: Ty,
    /// Whether the first parameter is `self`.
    pub has_self: bool,
}

/// How many bodies may be being checked at once, each because the one
/// before needs a type from it: a function without a written return type
/// calling another such function, and so on. Each level uses stack, so a
/// long enough chain of them would otherwise exhaust it.
pub(crate) const MAX_BODY_DEPTH: usize = 64;

#[derive(Default)]
pub(crate) struct State {
    /// What has been inferred so far, the return types of functions that
    /// don't write one and the types of constants included.
    pub results: TypeckResults,
    /// Bodies being checked, to cut cycles (recursion without a written
    /// return type).
    pub in_progress: HashSet<DefId>,
    pub done: HashSet<DefId>,
    /// The signatures of functions, worked out once each: every call site
    /// of a function asks for it.
    pub fn_sigs: HashMap<DefId, PolySig>,
}

pub(crate) struct Env<'p> {
    pub resolutions: &'p Resolutions,
    pub items: &'p ItemIndex,
    pub natives: &'p dyn NativeSignatures,
    /// The prelude's `Option` and `Result` enums; `None` in a program
    /// whose prelude does not define them.
    pub option: Option<DefId>,
    pub result: Option<DefId>,
    /// The prelude module, if the program has one.
    pub prelude: Option<DefId>,
    /// The type parameters of each struct, enum and function.
    pub generics: HashMap<DefId, Vec<GenericParam<'p>>>,
    pub bodies: Vec<Body<'p>>,
    pub body_of: HashMap<DefId, Body<'p>>,
    /// The `#[repr(..)]` enums, Xur and native, whose values are integers.
    pub repr_enums: HashSet<ReprEnum>,
    pub options: crate::Options,
    pub state: RefCell<State>,
    /// The finished results of checking this program, when the environment
    /// is for asking about types afterwards: nothing is inferred again, and
    /// what a body's type is comes from here.
    pub checked: Option<&'p TypeckResults>,
    /// The definition of each native function, found the first time one is
    /// asked for.
    native_fn_defs: OnceCell<HashMap<NativeFnId, DefId>>,
    /// The signature of each native function asked about so far: every
    /// call site of a function asks for it.
    native_signatures: RefCell<HashMap<NativeFnId, Rc<NativeSignature>>>,
}

/// An enum whose variants are integers.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(crate) enum ReprEnum {
    Xur(DefId),
    Native(NativeTypeId),
}

impl<'p> Env<'p> {
    pub fn new(
        program: &'p Program,
        items: &'p ItemIndex,
        natives: &'p dyn NativeSignatures,
    ) -> Self {
        let resolutions = program.resolutions();
        let lang = program.lang_items();
        let parent = |variant: DefId| resolutions.definitions().get(variant).parent;
        let mut indexer = Indexer {
            resolutions,
            generics: HashMap::new(),
            bodies: Vec::new(),
            current_impl: None,
        };
        for module in &program.krate.modules {
            indexer.visit_module(&module.ast);
        }
        let body_of = indexer.bodies.iter().map(|b| (b.def(), *b)).collect();
        let repr_enums = resolutions
            .repr_variants()
            .filter_map(|(variant, _)| {
                let def = resolutions.definitions().get(variant);
                match def.kind {
                    DefKind::NativeVariant(id) => Some(ReprEnum::Native(id)),
                    _ => def.parent.map(ReprEnum::Xur),
                }
            })
            .collect();
        Self {
            resolutions,
            items,
            natives,
            option: lang.and_then(|lang| parent(lang.some)),
            result: lang.and_then(|lang| parent(lang.ok)),
            prelude: program.krate.prelude.map(|idx| resolutions.module_def(idx)),
            generics: indexer.generics,
            bodies: indexer.bodies,
            body_of,
            repr_enums,
            options: crate::Options::default(),
            state: RefCell::default(),
            checked: None,
            native_fn_defs: OnceCell::new(),
            native_signatures: RefCell::default(),
        }
    }

    /// What the native function `id` takes and returns, as its program's
    /// [`NativeSignatures`] describe it.
    pub fn native_signature(&self, id: NativeFnId) -> Rc<NativeSignature> {
        if let Some(signature) = self.native_signatures.borrow().get(&id) {
            return Rc::clone(signature);
        }
        let signature = Rc::new(self.natives.function(id));
        self.native_signatures
            .borrow_mut()
            .insert(id, Rc::clone(&signature));
        signature
    }

    /// The native module the native function `id` is registered in: its
    /// own, or that of the type it is a function of. `None` for a function
    /// that belongs to no native module, such as an enum's built-in.
    pub fn native_fn_module(&self, id: NativeFnId) -> Option<DefId> {
        let defs = &self.resolutions.definitions();
        let by_id = self.native_fn_defs.get_or_init(|| {
            defs.iter()
                .filter_map(|(def, data)| match data.kind {
                    DefKind::NativeFn(id) => Some((id, def)),
                    _ => None,
                })
                .collect()
        });
        let mut owner = defs.get(*by_id.get(&id)?).parent?;
        if let DefKind::NativeType(_) = defs.get(owner).kind {
            owner = defs.get(owner).parent?;
        }
        (defs.get(owner).kind == DefKind::Mod && defs.get(owner).span.is_none()).then_some(owner)
    }

    pub fn params_of(&self, def: DefId) -> &[GenericParam<'p>] {
        self.generics.get(&def).map_or(&[], Vec::as_slice)
    }

    /// The struct or enum a struct or variant constructs.
    pub fn adt_of(&self, def: DefId) -> Option<DefId> {
        match self.resolutions.definitions().get(def).kind {
            DefKind::Struct | DefKind::Enum => Some(def),
            DefKind::Variant => self.resolutions.definitions().get(def).parent,
            _ => None,
        }
    }

    /// `Option<inner>`; unknown if the program has no `Option`.
    pub fn option_of(&self, inner: Ty) -> Ty {
        match self.option {
            Some(def) => Ty::Adt {
                def,
                args: vec![inner],
            },
            None => Ty::Unknown,
        }
    }

    /// `Result<ok, err>`; unknown if the program has no `Result`.
    pub fn result_of(&self, ok: Ty, err: Ty) -> Ty {
        match self.result {
            Some(def) => Ty::Adt {
                def,
                args: vec![ok, err],
            },
            None => Ty::Unknown,
        }
    }

    /// The type of `self` in `imp`, with the impl's parameters as params.
    pub fn impl_self_ty(&self, imp: &Impl) -> Ty {
        self.lower_ty(&imp.self_ty, None)
    }

    /// The signature of the function `def`. A return type that isn't
    /// written is inferred from the body.
    /// Whether the function `def` is wrapped by a `#[decorate(..)]`: its
    /// name then stands for whatever the decorator returns, whose
    /// parameters needn't be its own.
    pub fn is_decorated(&self, def: DefId) -> bool {
        matches!(self.items.get(def), Some(xur_resolve::ItemRef::Fn { .. }))
            && self.items.builtin_attrs(def).is_decorated()
    }

    pub fn fn_sig(&self, def: DefId) -> Option<PolySig> {
        if let Some(sig) = self.state.borrow().fn_sigs.get(&def) {
            return Some(sig.clone());
        }
        let Body::Fn { item, .. } = *self.body_of.get(&def)? else {
            return None;
        };
        let sig = self.lower_fn_sig(def)?;
        // An inferred return type is only final once the body is checked:
        // until then it is unknown to whoever asks from inside a cycle.
        let ret_is_final = match item.decl.output {
            xur_ast::FnRetTy::Ty(_) => true,
            xur_ast::FnRetTy::Default(_) => {
                self.checked.is_some() || self.state.borrow().done.contains(&def)
            }
        };
        if ret_is_final {
            let mut state = self.state.borrow_mut();
            state.fn_sigs.insert(def, sig.clone());
        }
        Some(sig)
    }

    /// Works out the signature of the function `def` from its declaration.
    fn lower_fn_sig(&self, def: DefId) -> Option<PolySig> {
        let Body::Fn { item, imp, .. } = *self.body_of.get(&def)? else {
            return None;
        };
        let self_ty = imp.map(|imp| self.impl_self_ty(imp));
        let impl_params = imp
            .map(|imp| self.generic_defs(&imp.generics))
            .unwrap_or_default();
        let fn_params = self.params_of(def).iter().map(|p| p.def).collect();
        let params = item
            .decl
            .inputs
            .iter()
            .map(|p| self.lower_ty(&p.ty, self_ty.as_ref()))
            .collect();
        let param_names = item
            .decl
            .inputs
            .iter()
            .map(|p| match &p.pat.kind {
                PatKind::Ident(ident) => ident.name.to_string(),
                _ => String::new(),
            })
            .collect();
        let has_self = takes_self(item);
        let ret = match &item.decl.output {
            xur_ast::FnRetTy::Ty(ty) => self.lower_ty(ty, self_ty.as_ref()),
            xur_ast::FnRetTy::Default(_) => self.inferred_ret(def),
        };
        Some(PolySig {
            impl_params,
            fn_params,
            params,
            param_names,
            ret,
            has_self,
        })
    }

    /// The type parameters `generics` declares.
    pub fn generic_defs(&self, generics: &Generics) -> Vec<DefId> {
        generics
            .params
            .iter()
            .filter_map(|p| self.resolutions.def_of_node(p.id))
            .collect()
    }

    /// The return type inferred from the body of `def`, checking it now if
    /// it hasn't been. `Unknown` inside a cycle.
    fn inferred_ret(&self, def: DefId) -> Ty {
        if let Some(checked) = self.checked {
            return checked.fn_returns.get(&def).cloned().unwrap_or(Ty::Unknown);
        }
        self.ensure_checked(def);
        let state = self.state.borrow();
        let inferred = state.results.fn_returns.get(&def);
        inferred.cloned().unwrap_or(Ty::Unknown)
    }

    /// Whether the function `def` takes `self`, read off its declaration.
    pub fn has_self(&self, def: DefId) -> bool {
        matches!(self.body_of.get(&def), Some(Body::Fn { item, .. }) if takes_self(item))
    }

    /// The type of the constant `def`.
    pub fn const_ty(&self, def: DefId) -> Ty {
        if let Some(Body::Const { item, .. }) = self.body_of.get(&def)
            && let Some(ty) = &item.ty
        {
            return self.lower_ty(ty, None);
        }
        if let Some(checked) = self.checked {
            return checked.const_tys.get(&def).cloned().unwrap_or(Ty::Unknown);
        }
        self.ensure_checked(def);
        let state = self.state.borrow();
        let ty = state.results.const_tys.get(&def);
        ty.cloned().unwrap_or(Ty::Unknown)
    }

    /// Checks the body of `def` unless it is done or being checked.
    ///
    /// Checking a body checks the bodies it needs the types of, and so on;
    /// past [`MAX_BODY_DEPTH`] bodies deep, `def` is left for later and is
    /// of unknown type to whoever asked, as inside a cycle.
    pub fn ensure_checked(&self, def: DefId) {
        if self.checked.is_some() {
            return;
        }
        {
            let state = self.state.borrow();
            if state.done.contains(&def)
                || state.in_progress.contains(&def)
                || state.in_progress.len() >= MAX_BODY_DEPTH
            {
                return;
            }
        }
        if let Some(&body) = self.body_of.get(&def) {
            self.state.borrow_mut().in_progress.insert(def);
            crate::infer::check_body(self, body);
            let mut state = self.state.borrow_mut();
            state.in_progress.remove(&def);
            state.done.insert(def);
        }
    }
}

/// Whether the first parameter of `item` is `self`.
fn takes_self(item: &xur_ast::Fn) -> bool {
    item.decl.inputs.first().is_some_and(
        |p| matches!(&p.pat.kind, PatKind::Ident(ident) if ident.name == SpecialIdent::SelfValue.symbol()),
    )
}

/// Finds every body and generic parameter list, nested items included.
struct Indexer<'p> {
    resolutions: &'p Resolutions,
    generics: HashMap<DefId, Vec<GenericParam<'p>>>,
    bodies: Vec<Body<'p>>,
    current_impl: Option<&'p Impl>,
}

impl<'p> Indexer<'p> {
    fn record_generics(&mut self, def: DefId, generics: &'p Generics) {
        let params = generics
            .params
            .iter()
            .filter_map(|p| {
                Some(GenericParam {
                    def: self.resolutions.def_of_node(p.id)?,
                    default: p.default.as_ref(),
                })
            })
            .collect();
        self.generics.insert(def, params);
    }
}

impl<'p> Visitor<'p> for Indexer<'p> {
    fn visit_item(&mut self, item: &'p Item) {
        let def = self.resolutions.def_of_node(item.id);
        match &item.kind {
            ItemKind::Fn(func) => {
                if let Some(def) = def {
                    self.record_generics(def, &func.generics);
                    self.bodies.push(Body::Fn {
                        def,
                        item: func,
                        imp: self.current_impl,
                    });
                }
                // Items nested in the body are not in this impl.
                let outer = self.current_impl.take();
                visit::walk_item(self, item);
                self.current_impl = outer;
                return;
            }
            ItemKind::Struct(_, generics, _) | ItemKind::Enum(_, generics, _) => {
                if let Some(def) = def {
                    self.record_generics(def, generics);
                }
            }
            ItemKind::Const(konst) => {
                if let Some(def) = def {
                    self.bodies.push(Body::Const { def, item: konst });
                }
            }
            ItemKind::Impl(imp) => {
                let outer = self.current_impl.replace(imp);
                visit::walk_item(self, item);
                self.current_impl = outer;
                return;
            }
            ItemKind::Use(_) => {}
        }
        visit::walk_item(self, item);
    }
}
