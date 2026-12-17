//! Types of native functions and values, from what the registry knows:
//! facet shapes, [`TypeDesc`]s, the type strings of raw signatures, and
//! return-type hints.

use facet::{Def, Facet, PointerType, Shape, StructKind, StructType, Type, UserType};
use xur_resolve::{NativeFnId, NativeTypeId, PrimTy};
use xur_runtime::TypeDesc;
use xur_runtime::registry::{ElemHint, ReturnHint, XurType};
use xur_span::Symbol;

use crate::env::Env;
use crate::ty::Ty;

/// What the type parameters in a native signature stand for: `T` is the
/// receiver's element (a list's item), `K`/`V` a map's key and value, `U`
/// one the call chooses (what a closure returns).
#[derive(Debug, Clone)]
pub(crate) struct NativeParams {
    pub t: Ty,
    pub u: Ty,
    pub k: Ty,
    pub v: Ty,
}

impl NativeParams {
    /// Every parameter `_`: a signature as the function checks it.
    pub fn unknown() -> Self {
        Self {
            t: Ty::Unknown,
            u: Ty::Unknown,
            k: Ty::Unknown,
            v: Ty::Unknown,
        }
    }

    fn named(&self, name: &str) -> Option<Ty> {
        Some(match name {
            "T" => self.t.clone(),
            "U" => self.u.clone(),
            "K" => self.k.clone(),
            "V" => self.v.clone(),
            _ => return None,
        })
    }

    /// `ElemHint::Param(n)`: the receiver's `n`th type argument.
    fn positional(&self, n: u8) -> Ty {
        match n {
            0 => self.t.clone(),
            1 => self.v.clone(),
            _ => Ty::Unknown,
        }
    }
}

/// A native function's parameter and return types.
#[derive(Debug, Clone)]
pub(crate) struct NativeSig {
    /// `None` when the function takes anything (a raw function that
    /// doesn't say).
    pub params: Option<Vec<Ty>>,
    pub param_names: Vec<String>,
    pub ret: Ty,
}

/// How a native function is called, which decides whether its signature
/// lists a receiver.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum NativeCall {
    /// By path, every parameter given as an argument.
    Path,
    /// As a method of a builtin type, whose signatures leave the receiver
    /// out.
    BuiltinMethod,
    /// As a method of the registered type, whose methods list the receiver
    /// first (and whose other functions don't take one).
    TypeMethod(NativeTypeId),
}

impl Env<'_> {
    /// The signature of the native function `id` called as `call`, without
    /// the receiver's parameter.
    pub fn native_sig(&self, id: NativeFnId, call: NativeCall, np: &NativeParams) -> NativeSig {
        let f = self.registry.function(id);
        if let Some(sig) = &f.signature {
            let skip = match call {
                NativeCall::TypeMethod(ty) => usize::from(matches!(
                    sig.param_types.first(),
                    Some(TypeDesc::Shape(shape)) if *shape == self.registry.type_shape(ty)
                )),
                NativeCall::Path | NativeCall::BuiltinMethod => 0,
            };
            let params: Vec<Ty> = sig.param_types[skip..]
                .iter()
                .map(|d| self.desc_ty(d, np))
                .collect();
            // Names are given either for every parameter or for those
            // after the receiver.
            let names_skip = if f.param_names.len() == sig.param_types.len() {
                skip
            } else {
                0
            };
            let param_names = f.param_names.iter().skip(names_skip).cloned().collect();
            let mut ret = self.desc_ty(&sig.ret_type, np);
            if ret.is_unknown()
                && let Some(hint) = f.return_hint
            {
                ret = self.hint_ty(hint, np);
            }
            return NativeSig {
                params: Some(params),
                param_names,
                ret,
            };
        }
        if let Some(raw) = &f.raw_sig {
            let params = raw.params.iter().map(|p| self.desc_ty(&p.ty, np)).collect();
            let param_names = raw.params.iter().map(|p| p.name.to_owned()).collect();
            let ret = match raw.lsp {
                Some(xur) => self.xur_ty(xur, np),
                None => raw.ret.as_ref().map_or(Ty::Unit, |d| self.desc_ty(d, np)),
            };
            return NativeSig {
                params: Some(params),
                param_names,
                ret,
            };
        }
        NativeSig {
            params: None,
            param_names: f.param_names.clone(),
            ret: f.return_hint.map_or(Ty::Unknown, |h| self.hint_ty(h, np)),
        }
    }

    fn hint_ty(&self, hint: ReturnHint, np: &NativeParams) -> Ty {
        match hint {
            ReturnHint::Shape(shape) => self.shape_ty(shape),
            ReturnHint::Xur(xur) => self.xur_ty(xur, np),
        }
    }

    fn xur_ty(&self, xur: XurType, np: &NativeParams) -> Ty {
        match xur {
            XurType::Unit => Ty::Unit,
            XurType::Ptr(target) => Ty::ptr(target.map_or(Ty::Unknown, |s| self.shape_ty(s))),
            XurType::List(elem) => Ty::list(elem.map_or(Ty::Unknown, |e| self.elem_ty(e, np))),
            XurType::Map(k, v) => Ty::map(
                k.map_or(Ty::Unknown, |s| self.shape_ty(s)),
                v.map_or(Ty::Unknown, |s| self.shape_ty(s)),
            ),
            XurType::Named(name, []) => self.name_ty(name, np),
            XurType::Named(name, params) => {
                let args = params.iter().map(|e| self.elem_ty(*e, np)).collect();
                self.named_ty(name, args, np)
            }
            XurType::Record => Ty::RECORD,
            XurType::Module => Ty::Module,
        }
    }

    fn elem_ty(&self, hint: ElemHint, np: &NativeParams) -> Ty {
        match hint {
            ElemHint::Shape(shape) => self.shape_ty(shape),
            ElemHint::Name(name) => self.name_ty(name, np),
            ElemHint::Param(n) => np.positional(n),
        }
    }

    /// The type a [`TypeDesc`] describes.
    pub fn desc_ty(&self, desc: &TypeDesc, np: &NativeParams) -> Ty {
        match desc {
            TypeDesc::Shape(shape) => self.shape_ty(shape),
            TypeDesc::Name(name) => self.name_ty(name, np),
            TypeDesc::Generic(name, args) => {
                let args = args.iter().map(|a| self.desc_ty(a, np)).collect();
                self.named_ty(name, args, np)
            }
            TypeDesc::Tuple(items) if items.is_empty() => Ty::Unit,
            TypeDesc::Tuple(items) => {
                Ty::Tuple(items.iter().map(|a| self.desc_ty(a, np)).collect())
            }
            TypeDesc::Fn { params, ret } => Ty::func(
                params.iter().map(|a| self.desc_ty(a, np)).collect(),
                self.desc_ty(ret, np),
            ),
            TypeDesc::Union(_) | TypeDesc::Alias(..) | TypeDesc::Unknown => Ty::Unknown,
        }
    }

    /// The type a type string names: `str`, `T`, `list<str>`,
    /// `fn(T) -> bool`, `Option<T>`.
    pub fn name_ty(&self, text: &str, np: &NativeParams) -> Ty {
        let mut parser = TypeStr {
            env: self,
            np,
            src: text.as_bytes(),
            pos: 0,
        };
        let ty = parser.ty();
        parser.skip_ws();
        if parser.pos == parser.src.len() {
            ty
        } else {
            Ty::Unknown
        }
    }

    /// A named type with its arguments: a builtin, a type parameter, a
    /// registered native type or a Xur type.
    fn named_ty(&self, name: &str, args: Vec<Ty>, np: &NativeParams) -> Ty {
        let mut args = args.into_iter();
        let mut next = || args.next().unwrap_or(Ty::Unknown);
        match name {
            "str" | "String" => return Ty::STR,
            "int" => return Ty::I64,
            "float" => return Ty::F64,
            "any" | "_" | "fn" | "Value" | "number" => return Ty::Unknown,
            "list" | "Vec" => return Ty::list(next()),
            "map" => {
                let k = next();
                return Ty::map(k, next());
            }
            "ptr" => return Ty::ptr(next()),
            "module" => return Ty::Module,
            "()" => return Ty::Unit,
            "Option" => return self.option_of(next()),
            "Result" => {
                let ok = next();
                let err = args.next().unwrap_or(Ty::STR);
                return self.result_of(ok, err);
            }
            _ => {}
        }
        if let Some(ty) = np.named(name) {
            return ty;
        }
        if let Some(prim) = PrimTy::from_name(Symbol::intern(name)) {
            return match prim {
                PrimTy::Map => Ty::map(Ty::Unknown, Ty::Unknown),
                other => Ty::Prim(other),
            };
        }
        if let Some(id) = self.registry.type_id_by_name(name) {
            return Ty::Native(id);
        }
        if let Some(def) = self.resolutions.find_type(name)
            && self.adt_of(def).is_some()
        {
            return self.adt_with_args(def, args.collect(), None);
        }
        Ty::Unknown
    }

    /// The Xur type of values of the Rust type `shape`.
    pub fn shape_ty(&self, shape: &'static Shape) -> Ty {
        if let Some(id) = self.registry.type_of_shape(shape) {
            return Ty::Native(id);
        }
        let seq = |elem: &'static Shape| {
            if elem == u8::SHAPE {
                Ty::BYTES
            } else {
                Ty::list(self.shape_ty(elem))
            }
        };
        match shape.def {
            Def::Option(o) => return self.option_of(self.shape_ty(o.t())),
            Def::Result(r) => return self.result_of(self.shape_ty(r.t()), self.shape_ty(r.e())),
            Def::List(l) => return seq(l.t()),
            Def::Array(a) => return seq(a.t()),
            Def::Slice(s) => return seq(s.t()),
            Def::Set(s) => return Ty::list(self.shape_ty(s.t())),
            Def::Map(m) => return Ty::map(self.shape_ty(m.k()), self.shape_ty(m.v())),
            Def::Pointer(p) => {
                if let Some(pointee) = p.pointee() {
                    return self.shape_ty(pointee);
                }
            }
            _ => {}
        }
        if let Type::Pointer(PointerType::Reference(p) | PointerType::Raw(p)) = shape.ty {
            return self.shape_ty(p.target());
        }
        if let Type::User(UserType::Struct(StructType {
            kind: StructKind::Tuple,
            fields,
            ..
        })) = shape.ty
        {
            if fields.is_empty() {
                return Ty::Unit;
            }
            return Ty::Tuple(fields.iter().map(|f| self.shape_ty(f.shape())).collect());
        }
        match shape.type_identifier {
            "String" | "str" => Ty::STR,
            "()" => Ty::Unit,
            ident => match PrimTy::from_name(Symbol::intern(ident)) {
                Some(PrimTy::Map | PrimTy::Type) | None => Ty::Unknown,
                Some(prim) => Ty::Prim(prim),
            },
        }
    }

    /// The type of the field `name` of values of the native type with
    /// `shape`, if it is a struct with such a field.
    pub fn native_field_ty(&self, shape: &'static Shape, name: &str) -> Option<Ty> {
        let Type::User(UserType::Struct(StructType { fields, .. })) = shape.ty else {
            return None;
        };
        let field = fields.iter().find(|f| f.name == name)?;
        Some(self.shape_ty(field.shape()))
    }
}

/// Parses a type string such as `fn(T) -> list<str>`.
struct TypeStr<'a, 'e> {
    env: &'a Env<'e>,
    np: &'a NativeParams,
    src: &'a [u8],
    pos: usize,
}

impl TypeStr<'_, '_> {
    fn skip_ws(&mut self) {
        while self.src.get(self.pos).is_some_and(u8::is_ascii_whitespace) {
            self.pos += 1;
        }
    }

    fn eat(&mut self, text: &str) -> bool {
        self.skip_ws();
        if self.src[self.pos..].starts_with(text.as_bytes()) {
            self.pos += text.len();
            true
        } else {
            false
        }
    }

    fn ident(&mut self) -> Option<&str> {
        self.skip_ws();
        let start = self.pos;
        while self
            .src
            .get(self.pos)
            .is_some_and(|b| b.is_ascii_alphanumeric() || *b == b'_')
        {
            self.pos += 1;
        }
        (self.pos > start).then(|| std::str::from_utf8(&self.src[start..self.pos]).unwrap_or(""))
    }

    /// Types separated by `,` up to `close`.
    fn list(&mut self, close: &str) -> Vec<Ty> {
        let mut tys = Vec::new();
        if self.eat(close) {
            return tys;
        }
        loop {
            tys.push(self.ty());
            if !self.eat(",") {
                break;
            }
        }
        self.eat(close);
        tys
    }

    fn ty(&mut self) -> Ty {
        // `!`: never returns.
        if self.eat("!") {
            return Ty::Never;
        }
        if self.eat("*") {
            return Ty::ptr(self.ty());
        }
        if self.eat("[") {
            let elem = self.ty();
            self.eat("]");
            return Ty::list(elem);
        }
        if self.eat("(") {
            let mut tys = self.list(")");
            return match tys.len() {
                0 => Ty::Unit,
                1 => tys.remove(0),
                _ => Ty::Tuple(tys),
            };
        }
        let Some(name) = self.ident().map(str::to_owned) else {
            return Ty::Unknown;
        };
        if name == "fn" && self.eat("(") {
            let params = self.list(")");
            let ret = if self.eat("->") { self.ty() } else { Ty::Unit };
            return Ty::func(params, ret);
        }
        let args = if self.eat("<") {
            self.list(">")
        } else {
            Vec::new()
        };
        self.env.named_ty(&name, args, self.np)
    }
}
