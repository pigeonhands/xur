//! `std::reflect::Layout`: where the fields of a struct live in memory, for
//! reading and writing binary data.
//!
//! A layout comes from a Xur struct's attributes, `reflect::layout::<T>()`:
//!
//! ```text
//! #[repr(C)]              // C's alignment and padding (also the default)
//! #[repr(packed)]         // no padding, alignment 1
//! #[repr(align(8))]       // at least this alignment
//! #[endian(Big)]          // byte order of the fields (`Little` by default)
//! struct Header {
//!     magic: u32
//!     #[field(offset = 8)] len: u16   // placed at this offset
//!     #[field(size = 16)] name: bytes // a fixed number of raw bytes
//!     inner: Other                    // another struct, laid out inside
//!     next: *Header                   // a pointer, 8 bytes
//! }
//! ```
//!
//! or is built at runtime, each method returning a new layout:
//!
//! ```text
//! Layout::new("Header").field("magic", "u32").field_at("len", "u16", 8).big_endian()
//! ```

#[cfg(feature = "mem-native")]
pub(crate) mod memory;

use std::sync::Arc;

use crate::describe::Record as RecordDesc;
use facet::Facet;
use xur_ast::{Attribute, LitKind};
use xur_resolve::{DefId, NormalizedArgument, NormalizedAttr, RtType};
use xur_runtime::convert::into_value;
use xur_runtime::desc::ListOf;
use xur_runtime::registry::RawSig;
use xur_runtime::{
    AdtInfo, Context, Dyn, IntValue, Pointee, Pointer, Record, Res, RunResult, RuntimeError,
    TypeDesc, TypeRef, Value, XurBytes, lock,
};
use xur_span::Symbol;

/// A struct's layout. Layouts never change once built, so they are shared.
#[derive(Facet, Clone)]
#[facet(opaque)]
pub(crate) struct Layout(Arc<LayoutData>);

#[derive(Clone)]
struct LayoutData {
    name: String,
    /// The Xur struct it was made from: reading gives one of those.
    /// Otherwise reading gives a record.
    ctor: Option<DefId>,
    fields: Vec<Field>,
    big_endian: bool,
    packed: bool,
    /// From `align(n)`.
    min_align: usize,
    size: usize,
    align: usize,
    /// How many layouts are nested inside each other below this one.
    depth: usize,
}

/// The largest layout, in bytes: one whose bytes can still be allocated.
const MAX_LAYOUT_SIZE: usize = 1 << 30;

/// How deep layouts nest; reading and writing recurse once per level.
const MAX_LAYOUT_DEPTH: usize = 32;

#[derive(Clone)]
struct Field {
    name: String,
    kind: Kind,
    /// From `#[field(offset = n)]`.
    at: Option<usize>,
    offset: usize,
}

#[derive(Clone)]
enum Kind {
    Int {
        size: usize,
        signed: bool,
    },
    Float {
        size: usize,
    },
    Bool,
    Bytes(usize),
    /// A pointer, of this pointer type.
    Pointer(RtType),
    Struct(Layout),
}

impl Kind {
    /// A primitive type by name: `u32`, `f64`, `bool`.
    fn primitive(name: &str) -> Option<Self> {
        let int = |size, signed| Some(Self::Int { size, signed });
        match name {
            "u8" => int(1, false),
            "u16" => int(2, false),
            "u32" => int(4, false),
            "u64" | "usize" => int(8, false),
            "i8" => int(1, true),
            "i16" => int(2, true),
            "i32" => int(4, true),
            "i64" | "isize" => int(8, true),
            "f32" => Some(Self::Float { size: 4 }),
            "f64" => Some(Self::Float { size: 8 }),
            "bool" => Some(Self::Bool),
            "ptr" => Some(Self::Pointer(RtType::Ptr(Box::new(RtType::Any)))),
            _ => None,
        }
    }

    fn from_rt_type(ty: &RtType) -> Option<Self> {
        use xur_resolve::PrimTy;
        let p = match ty {
            RtType::Prim(p) => p,
            RtType::Ptr(_) => return Some(Self::Pointer(ty.clone())),
            _ => return None,
        };
        match p {
            PrimTy::Bool => Some(Self::Bool),
            PrimTy::Float(kind) => Some(Self::Float {
                size: kind.bytes() as usize,
            }),
            PrimTy::Int(kind) => Self::primitive(kind.name()),
            // No fixed byte layout for these; `_` is avoided on purpose so a new
            // primitive forces a decision here.
            PrimTy::Str | PrimTy::Bytes | PrimTy::Map | PrimTy::Record | PrimTy::Type => None,
        }
    }

    fn size(&self) -> usize {
        match self {
            Self::Int { size, .. } | Self::Float { size } | Self::Bytes(size) => *size,
            Self::Bool => 1,
            Self::Pointer(_) => 8,
            Self::Struct(layout) => layout.0.size,
        }
    }

    fn align(&self) -> usize {
        match self {
            Self::Int { size, .. } | Self::Float { size } => *size,
            Self::Bool | Self::Bytes(_) => 1,
            Self::Pointer(_) => 8,
            Self::Struct(layout) => layout.0.align,
        }
    }

    fn name(&self) -> String {
        match self {
            &Self::Int { size, signed } => {
                format!("{}{}", if signed { 'i' } else { 'u' }, size * 8)
            }
            Self::Float { size } => format!("f{}", size * 8),
            Self::Bool => "bool".to_owned(),
            Self::Bytes(len) => format!("bytes[{len}]"),
            Self::Pointer(ty) => ty.to_string(),
            Self::Struct(layout) => layout.0.name.clone(),
        }
    }

    fn to_rt_type(&self) -> RtType {
        use xur_resolve::{FloatKind, IntKind, PrimTy};
        match self {
            Self::Bool => RtType::Prim(PrimTy::Bool),
            &Self::Float { size } => RtType::from(if size <= 4 {
                FloatKind::F32
            } else {
                FloatKind::F64
            }),
            &Self::Int { size, signed } => RtType::from(match (size, signed) {
                (1, false) => IntKind::U8,
                (2, false) => IntKind::U16,
                (4, false) => IntKind::U32,
                (8, false) => IntKind::U64,
                (1, true) => IntKind::I8,
                (2, true) => IntKind::I16,
                (4, true) => IntKind::I32,
                _ => IntKind::I64,
            }),
            Self::Bytes(_) => RtType::Prim(PrimTy::Bytes),
            Self::Pointer(ty) => ty.clone(),
            Self::Struct(_) => RtType::Any,
        }
    }
}

impl LayoutData {
    fn empty(name: String, ctor: Option<DefId>) -> Self {
        Self {
            name,
            ctor,
            fields: Vec::new(),
            big_endian: false,
            packed: false,
            min_align: 1,
            size: 0,
            align: 1,
            depth: 0,
        }
    }

    /// Places every field and works out the size and alignment: in order,
    /// each at the next offset aligned for it (or at its explicit offset),
    /// with the size rounded up to the alignment, as in C.
    fn compute(mut self) -> RunResult<Layout> {
        let too_large = |name: &str| {
            RuntimeError::new(format!(
                "`{name}` is larger than the {MAX_LAYOUT_SIZE} byte(s) a layout can describe"
            ))
        };
        let mut end: usize = 0;
        let mut align = 1;
        let mut depth = 0;
        for field in &mut self.fields {
            let field_align = if self.packed { 1 } else { field.kind.align() };
            field.offset = match field.at {
                Some(at) if at < end => {
                    return Err(RuntimeError::new(format!(
                        "field `{}` at offset {at} overlaps the field before it, which ends at {end}",
                        field.name
                    )));
                }
                Some(at) => at,
                None => end
                    .checked_next_multiple_of(field_align)
                    .ok_or_else(|| too_large(&self.name))?,
            };
            end = field
                .offset
                .checked_add(field.kind.size())
                .filter(|&end| end <= MAX_LAYOUT_SIZE)
                .ok_or_else(|| too_large(&self.name))?;
            align = align.max(field_align);
            if let Kind::Struct(inner) = &field.kind {
                depth = depth.max(inner.0.depth + 1);
            }
        }
        if depth > MAX_LAYOUT_DEPTH {
            return Err(RuntimeError::new(format!(
                "`{}` is nested too deeply (more than {MAX_LAYOUT_DEPTH} layouts inside each other)",
                self.name
            )));
        }
        self.depth = depth;
        self.align = align.max(self.min_align);
        self.size = end
            .checked_next_multiple_of(self.align)
            .filter(|&size| size <= MAX_LAYOUT_SIZE)
            .ok_or_else(|| too_large(&self.name))?;
        Ok(Layout(Arc::new(self)))
    }
}

impl Layout {
    pub(crate) fn byte_size(&self) -> usize {
        self.0.size
    }

    pub(crate) fn alignment(&self) -> usize {
        self.0.align
    }

    /// A copy of the layout's description, to build a changed layout from.
    fn data(&self) -> LayoutData {
        LayoutData::clone(&self.0)
    }

    fn field(&self, name: &str) -> RunResult<&Field> {
        self.0
            .fields
            .iter()
            .find(|field| field.name == name)
            .ok_or_else(|| RuntimeError::new(format!("`{}` has no field `{name}`", self.0.name)))
    }

    /// The value at `offset` in `data`: a struct if the layout came from
    /// one, or else a record.
    pub(crate) fn read(&self, data: &[u8], offset: usize) -> RunResult<Value> {
        if offset
            .checked_add(self.0.size)
            .is_none_or(|end| end > data.len())
        {
            return Err(RuntimeError::new(format!(
                "`{}` needs {} byte(s) at offset {offset}, but there are only {}",
                self.0.name,
                self.0.size,
                data.len()
            )));
        }
        let values = self
            .0
            .fields
            .iter()
            .map(|field| self.read_field(field, data, offset + field.offset))
            .collect::<RunResult<Vec<_>>>()?;
        Ok(match self.0.ctor {
            Some(ctor) => Value::adt(ctor, values),
            None => {
                let names = self
                    .0
                    .fields
                    .iter()
                    .map(|field| Symbol::intern(&field.name));
                Value::Record(Record::new(names.zip(values).collect()).into())
            }
        })
    }

    fn read_field(&self, field: &Field, data: &[u8], at: usize) -> RunResult<Value> {
        let raw = &data[at..at + field.kind.size()];
        Ok(match &field.kind {
            Kind::Int { signed, .. } => Value::Int(read_int(self.integer(raw), raw.len(), *signed)),
            Kind::Pointer(ty) => {
                let pointee = match ty {
                    RtType::Ptr(pointee) => Pointee::of(pointee),
                    _ => Pointee::Unknown,
                };
                Value::Ptr(Pointer::untyped(self.integer(raw)).typed(pointee))
            }
            Kind::Float { size } => {
                let mut raw = raw.to_vec();
                if self.0.big_endian {
                    raw.reverse();
                }
                Value::Float(match size {
                    4 => xur_runtime::FloatValue::F32(f32::from_le_bytes(
                        raw.try_into().unwrap_or_default(),
                    )),
                    _ => xur_runtime::FloatValue::F64(f64::from_le_bytes(
                        raw.try_into().unwrap_or_default(),
                    )),
                })
            }
            Kind::Bool => Value::Bool(raw[0] != 0),
            Kind::Bytes(_) => Value::bytes(raw.to_vec()),
            Kind::Struct(layout) => layout.read(data, at)?,
        })
    }

    /// The unsigned integer `raw` holds, at most 8 bytes in the layout's
    /// byte order.
    fn integer(&self, raw: &[u8]) -> u64 {
        let mut buf = [0u8; 8];
        if self.0.big_endian {
            buf[8 - raw.len()..].copy_from_slice(raw);
            u64::from_be_bytes(buf)
        } else {
            buf[..raw.len()].copy_from_slice(raw);
            u64::from_le_bytes(buf)
        }
    }

    /// Writes the fields of `value` at `offset` in `data`, leaving padding
    /// as it was.
    pub(crate) fn write(
        &self,
        cx: &mut dyn Context,
        data: &mut Vec<u8>,
        offset: usize,
        value: &Value,
    ) -> RunResult<()> {
        if offset
            .checked_add(self.0.size)
            .is_none_or(|end| end > data.len())
        {
            return Err(RuntimeError::new(format!(
                "`{}` needs {} byte(s) at offset {offset}, but there are only {}",
                self.0.name,
                self.0.size,
                data.len()
            )));
        }
        for field in &self.0.fields {
            let field_value = cx.field(value, &field.name)?;
            let at = offset + field.offset;
            if let Kind::Struct(layout) = &field.kind {
                layout.write(cx, data, at, &field_value)?;
                continue;
            }
            let raw = self.encode(field, &field_value, |value| cx.describe_type(value))?;
            data[at..at + raw.len()].copy_from_slice(&raw);
        }
        Ok(())
    }

    /// The bytes of `value` as `field`, which is not a struct. `describe`
    /// names the type of a value that isn't one of the field's.
    fn encode(
        &self,
        field: &Field,
        value: &Value,
        describe: impl FnOnce(&Value) -> String,
    ) -> RunResult<Vec<u8>> {
        Ok(match (&field.kind, value) {
            (Kind::Int { size, signed }, Value::Int(i)) => {
                if !int_fits(i, *size, *signed) {
                    return Err(RuntimeError::new(format!(
                        "{i} does not fit in field `{}` ({})",
                        field.name,
                        field.kind.name()
                    )));
                }
                let bytes = (i.to_i128() as i64).to_le_bytes();
                self.ordered(&bytes[..*size])
            }
            (Kind::Float { size: 4 }, Value::Float(f)) => self.ordered(&f.as_f32().to_le_bytes()),
            (Kind::Float { .. }, Value::Float(f)) => self.ordered(&f.as_f64().to_le_bytes()),
            (Kind::Bool, &Value::Bool(b)) => vec![b.into()],
            (Kind::Pointer(_), Value::Ptr(pointer)) => self.ordered(&pointer.address.to_le_bytes()),
            (Kind::Bytes(len), Value::Bytes(bytes)) => {
                let mut bytes = lock(bytes).clone();
                if bytes.len() > *len {
                    return Err(RuntimeError::new(format!(
                        "field `{}` holds {len} byte(s), not {}",
                        field.name,
                        bytes.len()
                    )));
                }
                bytes.resize(*len, 0);
                bytes
            }
            (kind, other) => {
                return Err(RuntimeError::new(format!(
                    "field `{}` is a {}, but the value is {}",
                    field.name,
                    kind.name(),
                    describe(other)
                )));
            }
        })
    }

    /// Little-endian bytes in the layout's byte order.
    fn ordered(&self, little: &[u8]) -> Vec<u8> {
        let mut bytes = little.to_vec();
        if self.0.big_endian {
            bytes.reverse();
        }
        bytes
    }

    /// The fields as records: `{ name, ty, offset, size }`.
    fn field_records(&self) -> Value {
        let fields = self
            .0
            .fields
            .iter()
            .map(|field| {
                let entries = [
                    ("name", Value::str(&field.name)),
                    ("ty", Value::ty(field.kind.to_rt_type())),
                    ("offset", Value::int(field.offset as i64)),
                    ("size", Value::int(field.kind.size() as i64)),
                ];
                let fields = entries
                    .into_iter()
                    .map(|(name, value)| (Symbol::intern(name), value))
                    .collect();
                Value::Record(Record::new(fields).into())
            })
            .collect();
        Value::list(fields)
    }
}

impl std::fmt::Display for Layout {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let data = &self.0;
        write!(
            f,
            "{} (size {}, align {}) {{",
            data.name, data.size, data.align
        )?;
        for (i, field) in data.fields.iter().enumerate() {
            let sep = if i == 0 { " " } else { ", " };
            write!(
                f,
                "{sep}{}: {} @ {}",
                field.name,
                field.kind.name(),
                field.offset
            )?;
        }
        write!(f, " }}")
    }
}

/// `value`, the low `size` bytes of an integer, as an `i64`.
fn read_int(value: u64, size: usize, signed: bool) -> xur_runtime::IntValue {
    use xur_runtime::IntValue;
    let bytes = value.to_le_bytes();
    if signed {
        match size {
            1 => IntValue::I8(bytes[0] as i8),
            2 => IntValue::I16(i16::from_le_bytes([bytes[0], bytes[1]])),
            4 => IntValue::I32(i32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]])),
            _ => IntValue::I64(i64::from_le_bytes(bytes)),
        }
    } else {
        match size {
            1 => IntValue::U8(bytes[0]),
            2 => IntValue::U16(u16::from_le_bytes([bytes[0], bytes[1]])),
            4 => IntValue::U32(u32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]])),
            _ => IntValue::U64(value),
        }
    }
}

fn int_fits(i: &xur_runtime::IntValue, size: usize, signed: bool) -> bool {
    let v = i.to_i128();
    let bits = size as u32 * 8;
    match (signed, bits) {
        (true, 64) => v >= i64::MIN as i128 && v <= i64::MAX as i128,
        (true, _) => v >= -(1i128 << (bits - 1)) && v < (1i128 << (bits - 1)),
        (false, 64) => v >= 0 && v <= u64::MAX as i128,
        (false, _) => v >= 0 && v < (1i128 << bits),
    }
}

// Layouts of Xur structs.

/// The layout of the struct `def`, from its attributes.
pub(crate) fn layout_of_def(cx: &dyn Context, def: DefId, depth: usize) -> RunResult<Layout> {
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
) -> RunResult<Kind> {
    if ty.name == "bytes" {
        return size
            .map(Kind::Bytes)
            .ok_or_else(|| RuntimeError::new("`bytes` fields need a size: `#[field(size = n)]`"));
    }
    if let Some(kind) = Kind::primitive(&ty.name) {
        return Ok(kind);
    }
    // Only the pointer is laid out, so a struct can point at its own type.
    if let Some(pointer @ RtType::Ptr(_)) = &ty.ty {
        return Ok(Kind::Pointer(pointer.clone()));
    }
    match ty.def {
        Some(def) => Ok(Kind::Struct(layout_of_def(cx, def, depth + 1)?)),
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

// Registration.

pub(super) fn register(module: &mut xur_runtime::registry::ModuleBuilder<'_>) {
    module
        .raw_function_sig(
            "layout",
            RawSig::new().returns(TypeDesc::of::<Layout>()),
            |cx, args| {
                let ([ty], []) = (cx.type_args(), args) else {
                    return Err(RuntimeError::new(
                        "`layout` takes a type argument: `layout::<T>()`",
                    ));
                };
                let Some(def) = ty.def else {
                    return Err(RuntimeError::new(format!("`{}` has no layout", ty.name)));
                };
                let layout = layout_of_def(cx, def, 0)?;
                into_value(cx, layout)
            },
        )
        .raw_function_sig(
            "layout_of",
            RawSig::new()
                .param("value", TypeDesc::ANY)
                .returns(TypeDesc::of::<Layout>()),
            |cx, args| {
                let [Value::Adt(adt)] = args else {
                    return Err(RuntimeError::new("`layout_of` takes a struct value"));
                };
                let layout = layout_of_def(cx, adt.ctor, 0)?;
                into_value(cx, layout)
            },
        );
    module
        .ty::<Layout>()
        .named_function("new", &["name"], |name: String| {
            Layout(Arc::new(LayoutData::empty(name, None)))
        })
        .method("name", |l: &Layout| l.0.name.clone())
        .method("size", |l: &Layout| l.0.size)
        .method("align", |l: &Layout| l.0.align)
        .method("is_big_endian", |l: &Layout| l.0.big_endian)
        .method("to_string", |l: &Layout| l.to_string())
        .method("fields", |l: &Layout| -> Dyn<ListOf<RecordDesc>> {
            Dyn::new(l.field_records())
        })
        .raw_method_sig(
            "offset_of",
            RawSig::new()
                .param("name", TypeDesc::STR)
                .returns(TypeDesc::of::<i64>()),
            |_, args| {
                let [_, Value::Str(name)] = args else {
                    return Err(RuntimeError::new("`offset_of` takes a field name"));
                };
                Ok(Value::int(layout_arg(args)?.field(name)?.offset as i64))
            },
        )
        .raw_method_sig(
            "field",
            RawSig::new()
                .param("name", TypeDesc::STR)
                .param("ty", TypeDesc::union([TypeDesc::TYPE, TypeDesc::STR]))
                .returns(TypeDesc::of::<Layout>()),
            |_, args| {
                let (name, kind) = match args {
                    [_, Value::Str(name), Value::Type(ty)] => {
                        let kind = Kind::from_rt_type(ty).ok_or_else(|| {
                            RuntimeError::new(format!("`{ty}` is not a primitive type"))
                        })?;
                        (name, kind)
                    }
                    [_, Value::Str(name), Value::Str(ty)] => {
                        let kind = Kind::primitive(ty).ok_or_else(|| {
                            RuntimeError::new(format!("`{ty}` is not a primitive type"))
                        })?;
                        (name, kind)
                    }
                    _ => {
                        return Err(RuntimeError::new(
                            "`field` takes a name and a type: `field(\"len\", u16)`",
                        ));
                    }
                };
                add_field(args, name, kind, None)
            },
        )
        .raw_method_sig(
            "field_at",
            RawSig::new()
                .param("name", TypeDesc::STR)
                .param("ty", TypeDesc::union([TypeDesc::TYPE, TypeDesc::STR]))
                .param("offset", TypeDesc::of::<usize>())
                .returns(TypeDesc::of::<Layout>()),
            |_, args| {
                let (name, kind, at) = match args {
                    [_, Value::Str(name), Value::Type(ty), Value::Int(at)] => {
                        let kind = Kind::from_rt_type(ty).ok_or_else(|| {
                            RuntimeError::new(format!("`{ty}` is not a primitive type"))
                        })?;
                        (name, kind, *at)
                    }
                    [_, Value::Str(name), Value::Str(ty), Value::Int(at)] => {
                        let kind = Kind::primitive(ty).ok_or_else(|| {
                            RuntimeError::new(format!("`{ty}` is not a primitive type"))
                        })?;
                        (name, kind, *at)
                    }
                    _ => {
                        return Err(RuntimeError::new(
                            "`field_at` takes a name, a type and an offset",
                        ));
                    }
                };
                add_field(args, name, kind, Some(usize_arg(at)?))
            },
        )
        .raw_method_sig(
            "bytes",
            RawSig::new()
                .param("name", TypeDesc::STR)
                .param("len", TypeDesc::of::<usize>())
                .returns(TypeDesc::of::<Layout>()),
            |_, args| {
                let [_, Value::Str(name), Value::Int(len)] = args else {
                    return Err(RuntimeError::new("`bytes` takes a name and a length"));
                };
                add_field(args, name, Kind::Bytes(usize_arg(*len)?), None)
            },
        )
        .raw_method_sig(
            "nested",
            RawSig::new()
                .param("name", TypeDesc::STR)
                .param("inner", TypeDesc::of::<Layout>())
                .returns(TypeDesc::of::<Layout>()),
            |_, args| {
                let [_, Value::Str(name), inner] = args else {
                    return Err(RuntimeError::new("`nested` takes a name and a layout"));
                };
                let inner = layout_arg(std::slice::from_ref(inner))?;
                add_field(args, name, Kind::Struct(inner), None)
            },
        )
        .raw_method_sig(
            "packed",
            RawSig::new().returns(TypeDesc::of::<Layout>()),
            |_, args| options(args, |data| data.packed = true),
        )
        .raw_method_sig(
            "big_endian",
            RawSig::new().returns(TypeDesc::of::<Layout>()),
            |_, args| options(args, |data| data.big_endian = true),
        )
        .raw_method_sig(
            "little_endian",
            RawSig::new().returns(TypeDesc::of::<Layout>()),
            |_, args| options(args, |data| data.big_endian = false),
        )
        .raw_method_sig(
            "aligned",
            RawSig::new()
                .param("align", TypeDesc::of::<usize>())
                .returns(TypeDesc::of::<Layout>()),
            |_, args| {
                let [_, Value::Int(align)] = args else {
                    return Err(RuntimeError::new("`aligned` takes an alignment"));
                };
                let align = usize_arg(*align)?;
                if !align.is_power_of_two() {
                    return Err(RuntimeError::new("alignments are powers of two"));
                }
                options(args, |data| data.min_align = align)
            },
        )
        // Reading untrusted bytes is recoverable (a bad offset/length is a
        // normal parse failure), so return a Result rather than a fatal raise.
        .named_method(
            "read",
            &["data", "offset"],
            |l: &Layout, data: XurBytes, offset: usize| -> Res<Value> {
                Res(l.read(&lock(&data.0), offset).map_err(|e| e.to_string()))
            },
        )
        .named_method(
            "from_bytes",
            &["data"],
            |l: &Layout, data: XurBytes| -> Res<Value> {
                Res(l.read(&lock(&data.0), 0).map_err(|e| e.to_string()))
            },
        )
        .raw_method_sig(
            "write",
            RawSig::new()
                .param("data", TypeDesc::BYTES)
                .param("offset", TypeDesc::of::<usize>())
                .param("value", TypeDesc::ANY),
            |cx, args| {
                let [_, Value::Bytes(data), Value::Int(offset), value] = args else {
                    return Err(RuntimeError::new(
                        "`write` takes bytes, an offset and a value",
                    ));
                };
                let layout = layout_arg(args)?;
                // Write into a copy, so the value's fields can be read while
                // the buffer is not locked, and a failed write changes nothing.
                let mut buffer = lock(data).clone();
                layout.write(cx, &mut buffer, usize_arg(*offset)?, value)?;
                *lock(data) = buffer;
                Ok(Value::Unit)
            },
        )
        .raw_method_sig(
            "to_bytes",
            RawSig::new()
                .param("value", TypeDesc::ANY)
                .returns(TypeDesc::of::<Vec<u8>>()),
            |cx, args| {
                let [_, value] = args else {
                    return Err(RuntimeError::new("`to_bytes` takes a value"));
                };
                let layout = layout_arg(args)?;
                let mut buffer = Vec::new();
                buffer.try_reserve_exact(layout.0.size).map_err(|_| {
                    RuntimeError::new(format!(
                        "not enough memory for the {} byte(s) of `{}`",
                        layout.0.size, layout.0.name
                    ))
                })?;
                buffer.resize(layout.0.size, 0);
                layout.write(cx, &mut buffer, 0, value)?;
                Ok(Value::bytes(buffer))
            },
        );
}

/// The layout of a function's one type argument, which takes no other
/// arguments than `args`.
pub(crate) fn type_arg_layout(cx: &dyn Context, args: &[Value], name: &str) -> RunResult<Layout> {
    let ([ty], []) = (cx.type_args(), args) else {
        return Err(RuntimeError::new(format!(
            "`{name}` takes a type argument: `{name}::<T>()`"
        )));
    };
    let Some(def) = ty.def else {
        return Err(RuntimeError::new(format!("`{}` has no layout", ty.name)));
    };
    layout_of_def(cx, def, 0)
}

fn layout_arg(args: &[Value]) -> RunResult<Layout> {
    match args.first() {
        Some(Value::Native(object)) => object.with(|layout: &Layout| layout.clone()),
        _ => None,
    }
    .ok_or_else(|| RuntimeError::new("expected a `Layout`"))
}

fn usize_arg(i: IntValue) -> RunResult<usize> {
    i.to_usize()
        .ok_or_else(|| RuntimeError::new(format!("{i} is not a valid size or offset")))
}

/// A copy of the layout with `name` added.
fn add_field(args: &[Value], name: &str, kind: Kind, at: Option<usize>) -> RunResult<Value> {
    let layout = layout_arg(args)?;
    if layout.0.fields.iter().any(|field| field.name == name) {
        return Err(RuntimeError::new(format!(
            "`{}` already has a field `{name}`",
            layout.0.name
        )));
    }
    let mut data = layout.data();
    data.fields.push(Field {
        name: name.to_owned(),
        kind,
        at,
        offset: 0,
    });
    native(&args[0], data.compute()?)
}

/// A copy of the layout with its options changed.
fn options(args: &[Value], change: impl FnOnce(&mut LayoutData)) -> RunResult<Value> {
    let mut data = layout_arg(args)?.data();
    change(&mut data);
    native(&args[0], data.compute()?)
}

/// A new native object of the same type as `like`.
fn native(like: &Value, layout: Layout) -> RunResult<Value> {
    let Value::Native(object) = like else {
        return Err(RuntimeError::new("expected a `Layout`"));
    };
    Ok(Value::native(xur_runtime::NativeObject::new(
        object.ty, layout,
    )))
}
