//! How types are named in Xur: in messages, hovers and generated docs.

use facet::{Def, Facet, PointerType, Shape, StructKind, StructType, Type, UserType};
use xur_resolve::NativeFnId;

use super::{ALIAS_INLINE_MAX, ElemHint, Registry, ReturnHint, XurType};
use crate::TypeDesc;

impl Registry {
    /// The xur display name for `shape`, mapping Rust types to their xur
    /// equivalents: `String` → `str`, `Vec<u8>` → `bytes`, `Vec<T>` →
    /// `list<T>`, `Option`/`Result` with their type arguments, registered
    /// types by their xur name, and falling back to the Rust name.
    pub fn shape_xur_name(&self, shape: &'static Shape) -> String {
        if let Some(id) = self.type_of_shape(shape) {
            return self.type_name(id);
        }
        let elem = |t: &'static Shape, wrap: &str| {
            if t == u8::SHAPE {
                "bytes".to_string()
            } else {
                format!("{wrap}<{}>", self.shape_xur_name(t))
            }
        };
        // `&T`, `Box<T>`, `Arc<T>`: what they point to.
        if let Type::Pointer(PointerType::Reference(p) | PointerType::Raw(p)) = shape.ty {
            return self.shape_xur_name(p.target());
        }
        if let Def::Pointer(p) = shape.def
            && let Some(pointee) = p.pointee()
        {
            return self.shape_xur_name(pointee);
        }
        // Tuples: `(str, i64)`.
        if let Type::User(UserType::Struct(StructType {
            kind: StructKind::Tuple,
            fields,
            ..
        })) = shape.ty
        {
            let items: Vec<_> = fields
                .iter()
                .map(|f| self.shape_xur_name(f.shape()))
                .collect();
            return format!("({})", items.join(", "));
        }
        match shape.def {
            Def::Option(o) => return format!("Option<{}>", self.shape_xur_name(o.t())),
            Def::Result(r) => {
                return format!(
                    "Result<{}, {}>",
                    self.shape_xur_name(r.t()),
                    self.shape_xur_name(r.e())
                );
            }
            Def::List(l) => return elem(l.t(), "list"),
            Def::Array(a) => return elem(a.t(), "list"),
            Def::Slice(sl) => return elem(sl.t(), "list"),
            Def::Set(set) => return format!("list<{}>", self.shape_xur_name(set.t())),
            Def::Map(m) => {
                return format!(
                    "map<{}, {}>",
                    self.shape_xur_name(m.k()),
                    self.shape_xur_name(m.v())
                );
            }
            _ => {}
        }
        match shape.type_identifier {
            "String" | "str" => "str".into(),
            ident => ident.into(),
        }
    }

    /// The display name of a [`TypeDesc`]. A named union with more than
    /// [`ALIAS_INLINE_MAX`] options shows its name.
    pub fn type_desc_name(&self, desc: &TypeDesc) -> String {
        match desc {
            TypeDesc::Shape(shape) => self.shape_xur_name(shape),
            TypeDesc::Name(name) => (*name).into(),
            TypeDesc::Generic(name, args) => {
                let args: Vec<_> = args.iter().map(|a| self.type_desc_name(a)).collect();
                format!("{name}<{}>", args.join(", "))
            }
            TypeDesc::Tuple(items) => {
                let items: Vec<_> = items.iter().map(|a| self.type_desc_name(a)).collect();
                format!("({})", items.join(", "))
            }
            TypeDesc::Alias(name, options) if options.len() > ALIAS_INLINE_MAX => (*name).into(),
            TypeDesc::Alias(_, options) | TypeDesc::Union(options) => {
                let options: Vec<_> = options.iter().map(|a| self.type_desc_name(a)).collect();
                options.join(" | ")
            }
            TypeDesc::Fn { params, ret } => {
                let params: Vec<_> = params.iter().map(|a| self.type_desc_name(a)).collect();
                format!("fn({}) -> {}", params.join(", "), self.type_desc_name(ret))
            }
            TypeDesc::Callback { ret } => match **ret {
                TypeDesc::Unknown => "fn".into(),
                ref ret => format!("fn(..) -> {}", self.type_desc_name(ret)),
            },
            TypeDesc::Param(name) => (*name).into(),
            TypeDesc::Native(id) => self.type_name(*id),
            TypeDesc::Applied(base, args) => {
                let args: Vec<_> = args.iter().map(|a| self.type_desc_name(a)).collect();
                format!("{}<{}>", self.type_desc_name(base), args.join(", "))
            }
            TypeDesc::Never => "!".into(),
            TypeDesc::Unknown => "_".into(),
        }
    }

    /// The return-type Shape of a native function (from its typed signature
    /// or a [`ReturnHint::Shape`] hint). Returns `None` for raw functions
    /// with no hint or an [`XurType`] hint.
    pub fn native_return_shape(&self, id: NativeFnId) -> Option<&'static Shape> {
        let f = self.function(id);
        if let Some(sig) = &f.signature {
            return Some(sig.ret);
        }
        match f.return_hint {
            Some(ReturnHint::Shape(s)) => Some(s),
            _ => None,
        }
    }

    /// The xur type name of a native function's return type, if known.
    pub fn native_return_name(&self, id: NativeFnId) -> Option<String> {
        let f = self.function(id);
        if let Some(sig) = &f.raw_sig {
            return Some(
                sig.ret
                    .as_ref()
                    .map_or_else(|| "()".into(), |t| self.type_desc_name(t)),
            );
        }
        if let Some(sig) = &f.signature {
            return Some(self.type_desc_name(&sig.ret_type));
        }
        match f.return_hint {
            Some(ReturnHint::Shape(s)) => Some(self.shape_xur_name(s)),
            Some(ReturnHint::Xur(xur)) => Some(self.xur_type_name(xur)),
            None => None,
        }
    }

    fn xur_type_name(&self, ty: XurType) -> String {
        match ty {
            XurType::Ptr(Some(inner)) => format!("*{}", self.shape_xur_name(inner)),
            XurType::Ptr(None) => "ptr".into(),
            XurType::List(None) => "list".into(),
            XurType::List(Some(hint)) => format!("list<{}>", self.elem_hint_name(hint)),
            XurType::Map(None, None) => "map".into(),
            XurType::Map(Some(k), Some(v)) => {
                format!(
                    "map<{}, {}>",
                    self.shape_xur_name(k),
                    self.shape_xur_name(v)
                )
            }
            XurType::Map(Some(k), None) => format!("map<{}, _>", self.shape_xur_name(k)),
            XurType::Map(None, Some(v)) => format!("map<_, {}>", self.shape_xur_name(v)),
            XurType::Named(name, []) => (*name).into(),
            XurType::Named(name, params) => {
                let args: Vec<_> = params.iter().map(|h| self.elem_hint_name(*h)).collect();
                format!("{name}<{}>", args.join(", "))
            }
            XurType::Record => "record".into(),
            XurType::Module => "module".into(),
            XurType::Unit => "()".into(),
        }
    }

    /// Sets the return-type hint on a raw function registered without a
    fn elem_hint_name(&self, hint: ElemHint) -> String {
        match hint {
            ElemHint::Shape(s) => self.shape_xur_name(s),
            ElemHint::Name(n) => n.into(),
            ElemHint::Param(n) => format!("T{n}"),
        }
    }

    /// Extract the xur name of the `index`th type parameter from a generic
    /// Shape: for `Result<T, E>`, index 0 → T, index 1 → E; for `Option<T>`,
    /// index 0 → T.
    pub fn shape_type_param(&self, shape: &'static Shape, index: usize) -> Option<String> {
        if let Ok(r) = shape.def.into_result() {
            return match index {
                0 => Some(self.shape_xur_name(r.t())),
                1 => Some(self.shape_xur_name(r.e())),
                _ => None,
            };
        }
        if let Ok(o) = shape.def.into_option() {
            return (index == 0).then(|| self.shape_xur_name(o.t()));
        }
        None
    }
}
