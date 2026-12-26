//! A struct's layout, from the attributes written on it and its fields.

use xur_ast::{Attribute, LitKind};
use xur_resolve::{DefId, NormalizedArgument, NormalizedAttr, RtType};

use super::{Field, FieldKind, Layout, LayoutData};
use crate::{AdtInfo, Context, RunResult, RuntimeError, TypeRef};

impl Layout {
    /// The layout of the struct or enum variant `def`, from its attributes.
    /// Reading by it gives one of those.
    pub fn of_struct(cx: &dyn Context, def: DefId) -> RunResult<Self> {
        layout_of_def(cx, def, 0)
    }
}

fn layout_of_def(cx: &dyn Context, def: DefId, depth: usize) -> RunResult<Layout> {
    let Some(info) = cx.adt_info(def) else {
        return Err(RuntimeError::new(
            "only structs and enum variants have layouts",
        ));
    };
    layout_of_adt(cx, &info, depth)
}

fn layout_of_adt(cx: &dyn Context, info: &AdtInfo, depth: usize) -> RunResult<Layout> {
    if depth > 32 {
        return Err(RuntimeError::new(format!(
            "`{}` contains itself",
            info.name
        )));
    }
    let mut data = LayoutData::empty(info.name.clone(), Some(info.ctor));
    for attr in &info.attrs {
        apply_struct_attr(&mut data, attr)?;
    }
    for (name, field) in info.field_names().into_iter().zip(&info.fields) {
        let mut at = None;
        let mut size = None;
        for attr in &field.attrs {
            let normalized = NormalizedAttr::new(attr);
            if normalized.name.is("field") {
                for (key, value) in name_values(&normalized)? {
                    match key.as_str() {
                        "offset" => at = Some(value),
                        "size" => size = Some(value),
                        _ => {
                            return Err(attr_error(
                                attr,
                                &normalized,
                                "expected `offset = n` or `size = n`",
                            ));
                        }
                    }
                }
            }
        }
        let kind = field_kind(cx, &field.ty, size, depth)
            .map_err(|error| RuntimeError::new(format!("field `{name}`: {}", error.message())))?;
        data.fields.push(Field {
            name,
            kind,
            at,
            offset: 0,
        });
    }
    data.compute()
}

fn field_kind(
    cx: &dyn Context,
    ty: &TypeRef,
    size: Option<usize>,
    depth: usize,
) -> RunResult<FieldKind> {
    if ty.name == "bytes" {
        return size
            .map(FieldKind::Bytes)
            .ok_or_else(|| RuntimeError::new("`bytes` fields need a size: `#[field(size = n)]`"));
    }
    if let Some(kind) = FieldKind::named(&ty.name) {
        return Ok(kind);
    }
    // Only the pointer is laid out, so a struct can point at its own type.
    if let Some(pointer @ RtType::Ptr(_)) = &ty.ty {
        return Ok(FieldKind::Pointer(pointer.clone()));
    }
    match ty.def {
        Some(def) => Ok(FieldKind::Struct(layout_of_def(cx, def, depth + 1)?)),
        None => Err(RuntimeError::new(format!("`{}` has no layout", ty.name))),
    }
}

/// `#[repr(..)]` and `#[endian(..)]`; other attributes are ignored.
fn apply_struct_attr(data: &mut LayoutData, attr: &Attribute) -> RunResult<()> {
    let normalized = NormalizedAttr::new(attr);
    if normalized.name.is("repr") {
        for argument in normalized.list() {
            match argument {
                NormalizedArgument::Word(name) if name.is("C") || name.is("Rust") => {}
                NormalizedArgument::Word(name) if name.is("packed") => data.packed = true,
                NormalizedArgument::List(name, arguments) if name.is("align") => {
                    let align = match arguments.as_slice() {
                        [NormalizedArgument::Literal(lit)] => match lit.kind {
                            LitKind::Int(n) if n > 0 && (n as u128).is_power_of_two() => {
                                usize::try_from(n).map_err(|_| {
                                    attr_error(attr, &normalized, "the alignment is too large")
                                })?
                            }
                            LitKind::Int(_)
                            | LitKind::Str(_)
                            | LitKind::ByteStr(_)
                            | LitKind::Float(_)
                            | LitKind::Bool(_)
                            | LitKind::Err => {
                                return Err(attr_error(
                                    attr,
                                    &normalized,
                                    "alignments are powers of two",
                                ));
                            }
                        },
                        _ => return Err(attr_error(attr, &normalized, "expected `align(n)`")),
                    };
                    data.min_align = data.min_align.max(align);
                }
                NormalizedArgument::Word(_)
                | NormalizedArgument::Pair(..)
                | NormalizedArgument::List(..) => {
                    return Err(attr_error(
                        attr,
                        &normalized,
                        "expected `C`, `packed` or `align(n)`",
                    ));
                }
                // A literal alone names no representation.
                NormalizedArgument::Literal(_) => {}
            }
        }
    } else if normalized.name.is("endian") {
        for argument in normalized.list() {
            let name = match argument {
                NormalizedArgument::Word(name)
                | NormalizedArgument::Pair(name, _)
                | NormalizedArgument::List(name, _) => name,
                NormalizedArgument::Literal(_) => continue,
            };
            data.big_endian = if name.is("Little") {
                false
            } else if name.is("Big") {
                true
            } else {
                return Err(attr_error(attr, &normalized, "expected `Little` or `Big`"));
            };
        }
    }
    Ok(())
}

/// The `key = n` items of a `#[field(key = n, ...)]`.
fn name_values(field: &NormalizedAttr) -> RunResult<Vec<(String, usize)>> {
    field
        .list()
        .iter()
        .filter(|argument| !matches!(argument, NormalizedArgument::Literal(_)))
        .map(|argument| match argument {
            NormalizedArgument::Pair(name, lit) if name.single().is_some() => {
                let key = name.joined();
                match lit.kind {
                    LitKind::Int(n) => usize::try_from(n).map(|n| (key.clone(), n)).map_err(|_| {
                        RuntimeError::new(format!("`{key}` is not a size or offset that fits"))
                    }),
                    LitKind::Str(_)
                    | LitKind::ByteStr(_)
                    | LitKind::Float(_)
                    | LitKind::Bool(_)
                    | LitKind::Err => Err(RuntimeError::new(format!("`{key}` must be a number"))),
                }
            }
            NormalizedArgument::Pair(..)
            | NormalizedArgument::Word(_)
            | NormalizedArgument::List(..)
            | NormalizedArgument::Literal(_) => Err(RuntimeError::new("expected `name = value`")),
        })
        .collect()
}

fn attr_error(attr: &Attribute, normalized: &NormalizedAttr, expected: &str) -> RuntimeError {
    let name = normalized.name.single();
    let name = name.as_ref().map_or("attribute", |name| name.as_str());
    RuntimeError::new(format!("bad `#[{name}(..)]`: {expected}")).at(attr.span)
}
