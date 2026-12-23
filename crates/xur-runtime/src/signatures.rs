//! The registry as the type checker sees it: [`NativeSignatures`] for a
//! [`Registry`].
//!
//! A native function is registered with Rust types (facet shapes),
//! [`TypeDesc`]s and return hints. Here each becomes a [`NativeTy`], the
//! description the checker reads, so the checker needs neither the
//! registry nor facet.

use facet::{Def, Facet, PointerType, Shape, StructKind, StructType, Type, UserType};
use xur_resolve::{NativeFnId, NativeTypeId, PrimTy};
use xur_span::Symbol;
use xur_types::{
    BuiltinReceiver, NativeParam, NativeParameters, NativeSignature, NativeSignatures, NativeTy,
};

use crate::registry::{ElemHint, Registry, ReturnHint, XurType};
use crate::{BuiltinType, TypeDesc};

impl NativeSignatures for Registry {
    fn function(&self, function: NativeFnId) -> NativeSignature {
        let registered = self.function(function);
        let parameters = if let Some(signature) = &registered.signature {
            NativeParameters::Typed {
                params: signature
                    .param_types
                    .iter()
                    .map(|param| self.described_ty(param))
                    .collect(),
                required: signature.required,
                receiver_first: signature.receiver_first,
                rest: signature.rest,
                ret: self.described_ty(&signature.ret_type),
            }
        } else if let Some(raw) = &registered.raw_sig {
            NativeParameters::Declared {
                params: raw
                    .params
                    .iter()
                    .map(|param| NativeParam {
                        name: param.name.to_owned(),
                        ty: self.described_ty(&param.ty),
                        optional: param.optional,
                        rest: param.rest,
                    })
                    .collect(),
                ret: raw.ret.as_ref().map(|ret| self.described_ty(ret)),
                inferred_ret: raw.lsp.map(|inferred| self.xur_ty(inferred)),
            }
        } else {
            NativeParameters::Unknown
        };
        NativeSignature {
            param_names: registered.param_names.clone(),
            parameters,
            return_hint: registered.return_hint.map(|hint| match hint {
                ReturnHint::Shape(shape) => self.shape_ty(shape),
                ReturnHint::Xur(xur) => self.xur_ty(xur),
            }),
        }
    }

    fn is_method_of(&self, function: NativeFnId, ty: NativeTypeId) -> bool {
        let registered = self.function(function);
        registered.signature.as_ref().is_some_and(|signature| {
            matches!(
                signature.param_types.first(),
                Some(TypeDesc::Shape(shape)) if *shape == self.type_shape(ty)
            )
        })
    }

    fn type_name(&self, ty: NativeTypeId) -> String {
        self.type_name(ty)
    }

    fn type_named(&self, name: &str) -> Option<NativeTypeId> {
        self.type_id_by_name(name)
    }

    fn type_fields(&self, ty: NativeTypeId) -> Option<Vec<String>> {
        let fields = struct_fields(self.type_shape(ty))?;
        Some(fields.iter().map(|field| field.name.to_owned()).collect())
    }

    fn type_field(&self, ty: NativeTypeId, name: &str) -> Option<NativeTy> {
        let fields = struct_fields(self.type_shape(ty))?;
        let field = fields.iter().find(|field| field.name == name)?;
        Some(self.shape_ty(field.shape()))
    }

    fn type_methods(&self, ty: NativeTypeId) -> Vec<String> {
        self.type_methods(ty)
    }

    fn type_function(&self, ty: NativeTypeId, name: &str) -> Option<NativeFnId> {
        self.type_function(ty, name)
    }

    fn builtin_method(&self, receiver: BuiltinReceiver, name: &str) -> Option<NativeFnId> {
        self.builtin_method(builtin_type(receiver), name)
    }

    fn builtin_methods(&self, receiver: BuiltinReceiver) -> Vec<String> {
        self.builtin_methods(builtin_type(receiver))
    }
}

/// The fields of the Rust type `shape`, if it is a struct.
fn struct_fields(shape: &'static Shape) -> Option<&'static [facet::Field]> {
    match shape.ty {
        Type::User(UserType::Struct(StructType { fields, .. })) => Some(fields),
        _ => None,
    }
}

fn builtin_type(receiver: BuiltinReceiver) -> BuiltinType {
    match receiver {
        BuiltinReceiver::Bool => BuiltinType::Bool,
        BuiltinReceiver::Int => BuiltinType::Int,
        BuiltinReceiver::Float => BuiltinType::Float,
        BuiltinReceiver::Str => BuiltinType::Str,
        BuiltinReceiver::Tuple => BuiltinType::Tuple,
        BuiltinReceiver::List => BuiltinType::List,
        BuiltinReceiver::Map => BuiltinType::Map,
        BuiltinReceiver::Bytes => BuiltinType::Bytes,
        BuiltinReceiver::Ptr => BuiltinType::Ptr,
        BuiltinReceiver::Range => BuiltinType::Range,
        BuiltinReceiver::Record => BuiltinType::Record,
        BuiltinReceiver::Struct => BuiltinType::Struct,
    }
}

impl Registry {
    /// What a [`TypeDesc`] describes.
    fn described_ty(&self, desc: &TypeDesc) -> NativeTy {
        let all = |items: &[TypeDesc]| -> Vec<NativeTy> {
            items.iter().map(|item| self.described_ty(item)).collect()
        };
        match desc {
            TypeDesc::Shape(shape) => self.shape_ty(shape),
            TypeDesc::Name(name) => NativeTy::named(name.trim()),
            TypeDesc::Generic(name, args) => NativeTy::Named((*name).to_owned(), all(args)),
            TypeDesc::Tuple(items) if items.is_empty() => NativeTy::Unit,
            TypeDesc::Tuple(items) => NativeTy::Tuple(all(items)),
            TypeDesc::Fn { params, ret } => NativeTy::func(all(params), self.described_ty(ret)),
            TypeDesc::Union(options) | TypeDesc::Alias(_, options) => NativeTy::Union(all(options)),
            TypeDesc::Param(name) => NativeTy::Param((*name).to_owned()),
            TypeDesc::Native(id) => NativeTy::Native(*id),
            // Native types don't carry type arguments statically.
            TypeDesc::Applied(base, _) => self.described_ty(base),
            TypeDesc::Never => NativeTy::Never,
            // Takes any arguments: nothing to check them against.
            TypeDesc::Callback { .. } | TypeDesc::Unknown => NativeTy::Unknown,
        }
    }

    /// A Xur type with no Rust equivalent, as a hint gives it.
    fn xur_ty(&self, xur: XurType) -> NativeTy {
        let shape_or_unknown =
            |shape: Option<&'static Shape>| shape.map_or(NativeTy::Unknown, |s| self.shape_ty(s));
        match xur {
            XurType::Unit => NativeTy::Unit,
            XurType::Ptr(target) => NativeTy::ptr(shape_or_unknown(target)),
            XurType::List(elem) => {
                NativeTy::list(elem.map_or(NativeTy::Unknown, |e| self.elem_ty(e)))
            }
            XurType::Map(key, value) => {
                NativeTy::map(shape_or_unknown(key), shape_or_unknown(value))
            }
            XurType::Named(name, []) => NativeTy::named(name.trim()),
            XurType::Named(name, params) => NativeTy::Named(
                name.to_owned(),
                params.iter().map(|elem| self.elem_ty(*elem)).collect(),
            ),
            XurType::Record => NativeTy::Prim(PrimTy::Record),
            XurType::Module => NativeTy::Module,
        }
    }

    fn elem_ty(&self, hint: ElemHint) -> NativeTy {
        match hint {
            ElemHint::Shape(shape) => self.shape_ty(shape),
            ElemHint::Name(name) => NativeTy::named(name.trim()),
            ElemHint::Param(n) => NativeTy::ReceiverArg(n),
        }
    }

    /// The Xur type of values of the Rust type `shape`.
    fn shape_ty(&self, shape: &'static Shape) -> NativeTy {
        if let Some(id) = self.type_of_shape(shape) {
            return NativeTy::Native(id);
        }
        let seq = |elem: &'static Shape| {
            if elem == u8::SHAPE {
                NativeTy::Prim(PrimTy::Bytes)
            } else {
                NativeTy::list(self.shape_ty(elem))
            }
        };
        match shape.def {
            Def::Option(o) => return NativeTy::option(self.shape_ty(o.t())),
            Def::Result(r) => {
                return NativeTy::result(self.shape_ty(r.t()), self.shape_ty(r.e()));
            }
            Def::List(l) => return seq(l.t()),
            Def::Array(a) => return seq(a.t()),
            Def::Slice(s) => return seq(s.t()),
            Def::Set(s) => return NativeTy::list(self.shape_ty(s.t())),
            Def::Map(m) => return NativeTy::map(self.shape_ty(m.k()), self.shape_ty(m.v())),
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
                return NativeTy::Unit;
            }
            return NativeTy::Tuple(fields.iter().map(|f| self.shape_ty(f.shape())).collect());
        }
        match shape.type_identifier {
            "String" | "str" => NativeTy::Prim(PrimTy::Str),
            "()" => NativeTy::Unit,
            ident => match PrimTy::from_name(Symbol::intern(ident)) {
                Some(PrimTy::Map | PrimTy::Type) | None => NativeTy::Unknown,
                Some(prim) => NativeTy::Prim(prim),
            },
        }
    }
}
