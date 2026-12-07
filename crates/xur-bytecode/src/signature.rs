//! A function's complete written signature, for hosts that call script
//! functions with arguments they build (such as a form in a web page).
//!
//! Unlike [`RtType`](crate::RtType), which keeps only what a runtime check
//! needs, a [`TypeSig`] keeps everything written: list element types, the
//! fields of structs (recursively), the variants of enums, and the type
//! arguments of native types (`web::Slider<u8>`). Attributes on fields are the
//! registry's: read them with `resolutions.attribute(AttrTarget::Field(..))`.

use xur_ast::{FieldDef, FnRetTy, PatKind, Ty, TyKind};
use xur_resolve::{DefId, DefKind, Namespace, PrimTy, Program, Res, Resolutions};
use xur_span::{SourceMap, Span, Symbol};

use crate::ItemIndex;

/// A function's parameters and return type.
#[derive(Debug, Clone, PartialEq)]
pub struct FnSig {
    pub params: Vec<ParamSig>,
    pub ret: TypeSig,
}

#[derive(Debug, Clone, PartialEq)]
pub struct ParamSig {
    /// The parameter's name, or `_` for a pattern that isn't a plain name.
    pub name: String,
    pub ty: TypeSig,
}

/// A written type, in full.
#[derive(Debug, Clone, PartialEq)]
pub enum TypeSig {
    Unit,
    Bool,
    Str,
    Bytes,
    Map,
    /// An integer type and its range, e.g. `u8` (0 to 255).
    Int {
        name: &'static str,
        min: i128,
        max: i128,
    },
    Float {
        name: &'static str,
    },
    /// `[T]`
    List(Box<TypeSig>),
    /// `(A, B)`
    Tuple(Vec<TypeSig>),
    /// A user struct and its fields, in declaration order.
    Struct {
        def: DefId,
        name: String,
        fields: Vec<FieldSig>,
    },
    /// A user enum and its variants, in declaration order.
    Enum {
        def: DefId,
        name: String,
        variants: Vec<VariantSig>,
    },
    /// A type a native module registered, with any type arguments written
    /// after it (`Slider<u8>` has `[u8]`).
    Native {
        def: DefId,
        name: String,
        args: Vec<TypeSig>,
    },
    /// A struct met again inside its own fields; see the outer one for its
    /// fields.
    Recursive {
        def: DefId,
        name: String,
    },
    /// An inferred, generic, pointer, function or record type: anything.
    Any,
}

#[derive(Debug, Clone, PartialEq)]
pub struct FieldSig {
    /// The field's name, or its position for a tuple struct.
    pub name: String,
    pub ty: TypeSig,
    /// Its `///` doc comment, if it has one.
    pub doc: Option<String>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct VariantSig {
    pub def: DefId,
    pub name: String,
    /// Whether it has no fields (`Red`, not `Rgb(u8, u8, u8)`).
    pub unit: bool,
    /// Its fields in declaration order: named (`Rect { w, h }`) or by
    /// position (`Circle(f64)` has `0`).
    pub fields: Vec<FieldSig>,
    /// Its `///` doc comment, if it has one.
    pub doc: Option<String>,
}

/// The signature of the top-level function `name` in the program's root
/// module, or `None` if there is no such function.
pub fn fn_signature(program: &Program, index: &ItemIndex, name: &str) -> Option<FnSig> {
    let resolutions = program.resolutions();
    let root = resolutions.module_defs[program.krate.root.0];
    let Some(Res::Def(DefKind::Fn, def)) =
        resolutions.lookup(root, Namespace::Value, Symbol::intern(name))
    else {
        return None;
    };
    let crate::ItemRef::Fn { item, .. } = index.get(def)? else {
        return None;
    };
    let sigs = Sigs {
        resolutions,
        index,
        source_map: &program.krate.source_map,
        seen: Vec::new(),
    };
    let mut sigs = sigs;
    let params = item
        .decl
        .inputs
        .iter()
        .map(|param| ParamSig {
            name: match &param.pat.kind {
                PatKind::Ident(ident) => ident.name.to_string(),
                _ => "_".to_owned(),
            },
            ty: sigs.ty(&param.ty),
        })
        .collect();
    let ret = match &item.decl.output {
        FnRetTy::Default(_) => TypeSig::Unit,
        FnRetTy::Ty(ty) => sigs.ty(ty),
    };
    Some(FnSig { params, ret })
}

struct Sigs<'a> {
    resolutions: &'a Resolutions,
    index: &'a ItemIndex,
    /// The source, for doc comments (the AST doesn't keep them).
    source_map: &'a SourceMap,
    /// The structs and enums being expanded, to stop at recursive ones.
    seen: Vec<DefId>,
}

impl Sigs<'_> {
    fn ty(&mut self, ty: &Ty) -> TypeSig {
        match &ty.kind {
            TyKind::Path(path) => {
                let args = || {
                    path.segments
                        .last()
                        .and_then(|segment| segment.args.as_ref())
                        .map(|args| args.args.as_slice())
                        .unwrap_or_default()
                };
                match self.resolutions.res.get(&path.id) {
                    Some(Res::PrimTy(prim)) => prim_sig(*prim),
                    Some(&Res::Def(DefKind::Struct, def)) => self.strukt(def),
                    Some(&Res::Def(DefKind::Enum, def)) => self.enum_sig(def),
                    Some(&Res::Def(DefKind::NativeType(_), def)) => TypeSig::Native {
                        def,
                        name: self.resolutions.def_path(def),
                        args: args().iter().map(|ty| self.ty(ty)).collect(),
                    },
                    _ => TypeSig::Any,
                }
            }
            TyKind::Tuple(tys) if tys.is_empty() => TypeSig::Unit,
            TyKind::Tuple(tys) => TypeSig::Tuple(tys.iter().map(|ty| self.ty(ty)).collect()),
            TyKind::Paren(ty) => self.ty(ty),
            TyKind::List(ty) => TypeSig::List(Box::new(self.ty(ty))),
            TyKind::Ptr(_)
            | TyKind::Fn { .. }
            | TyKind::Record
            | TyKind::Infer
            | TyKind::ImplicitSelf
            | TyKind::Err => TypeSig::Any,
        }
    }

    fn strukt(&mut self, def: DefId) -> TypeSig {
        let name = self.resolutions.def_path(def);
        if self.seen.contains(&def) {
            return TypeSig::Recursive { def, name };
        }
        self.seen.push(def);
        let fields = self
            .index
            .fields(def)
            .unwrap_or_default()
            .iter()
            .enumerate()
            .map(|(i, field)| self.field(i, field))
            .collect();
        self.seen.pop();
        TypeSig::Struct { def, name, fields }
    }

    fn field(&mut self, i: usize, field: &FieldDef) -> FieldSig {
        FieldSig {
            name: field
                .ident
                .map(|ident| ident.name.to_string())
                .unwrap_or_else(|| i.to_string()),
            ty: self.ty(&field.ty),
            doc: doc_above(self.source_map, field.span),
        }
    }

    fn enum_sig(&mut self, def: DefId) -> TypeSig {
        let name = self.resolutions.def_path(def);
        if self.seen.contains(&def) {
            return TypeSig::Recursive { def, name };
        }
        self.seen.push(def);
        let found: Vec<_> = self
            .resolutions
            .defs
            .iter()
            .filter(|(_, data)| data.kind == DefKind::Variant && data.parent == Some(def))
            .map(|(variant, data)| (variant, data.name.to_string(), data.span))
            .collect();
        let variants = found
            .into_iter()
            .map(|(variant, name, span)| {
                let fields: Vec<_> = self
                    .index
                    .fields(variant)
                    .unwrap_or_default()
                    .iter()
                    .enumerate()
                    .map(|(i, field)| self.field(i, field))
                    .collect();
                VariantSig {
                    def: variant,
                    name,
                    unit: fields.is_empty(),
                    fields,
                    doc: span.and_then(|span| doc_above(self.source_map, span)),
                }
            })
            .collect();
        self.seen.pop();
        TypeSig::Enum {
            def,
            name,
            variants,
        }
    }
}

/// The `///` comment written on the lines just above the line of `span`
/// (attributes between them are skipped), as one paragraph.
fn doc_above(source_map: &SourceMap, span: Span) -> Option<String> {
    let file = source_map.lookup_file(span.start);
    let at = span.start.checked_sub(file.start)?;
    let before = file.src.get(..at)?;
    // The text before the item on its own line, then the lines above it.
    let line_start = before.rfind('\n').map_or(0, |i| i + 1);
    if !before[line_start..].trim().is_empty() {
        // Not the first thing on its line (`A, /// doc` isn't how docs go).
        let prefix = before[line_start..].trim();
        if !prefix.starts_with("#[") && !prefix.starts_with("pub") {
            return None;
        }
    }
    let mut lines = Vec::new();
    for line in before[..line_start].lines().rev() {
        let line = line.trim();
        if let Some(text) = line.strip_prefix("///") {
            lines.push(text.strip_prefix(' ').unwrap_or(text).trim_end());
        } else if line.starts_with("#[") {
            continue;
        } else {
            break;
        }
    }
    lines.reverse();
    let text = lines.join(" ").trim().to_owned();
    (!text.is_empty()).then_some(text)
}

fn prim_sig(prim: PrimTy) -> TypeSig {
    match prim {
        PrimTy::Bool => TypeSig::Bool,
        PrimTy::Str => TypeSig::Str,
        PrimTy::Bytes => TypeSig::Bytes,
        PrimTy::Map => TypeSig::Map,
        PrimTy::Int(kind) => TypeSig::Int {
            name: kind.name(),
            min: kind.min(),
            max: kind.max(),
        },
        PrimTy::Float(kind) => TypeSig::Float { name: kind.name() },
        PrimTy::Record | PrimTy::Type => TypeSig::Any,
    }
}
