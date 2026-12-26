//! How a struct is laid out in memory: where its fields are, for reading and
//! writing binary data.
//!
//! [`Layout::of_struct`] reads it from a Xur struct's attributes:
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
//! or it is built a field at a time:
//!
//! ```
//! use xur_runtime::layout::{FieldKind, Layout};
//!
//! let header = Layout::new("Header")
//!     .with_field("magic", FieldKind::Int { size: 4, signed: false }, None)?
//!     .with_field("len", FieldKind::Int { size: 2, signed: false }, Some(8))?;
//! assert_eq!(header.field("len")?.offset(), 8);
//! assert_eq!((header.size(), header.align()), (12, 4));
//! # Ok::<(), xur_runtime::RuntimeError>(())
//! ```

mod access;
mod attributes;

use std::sync::Arc;

use facet::Facet;
use xur_resolve::{DefId, FloatKind, IntKind, PrimTy, RtType};
use xur_span::Symbol;

pub use access::{FieldPlace, read_scalar_at};

use crate::{
    Context, FloatValue, ForeignPtr, IntValue, Memory, Place, Pointee, Pointer, Record, RunResult,
    RuntimeError, Value, lock,
};

/// A struct's layout. Layouts never change once built, so they are shared.
#[derive(Debug, Facet, Clone)]
#[facet(opaque)]
pub struct Layout(Arc<LayoutData>);

#[derive(Debug, Clone)]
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

/// A field of a [`Layout`]: its name, what it holds and where it is.
#[derive(Debug, Clone)]
pub struct Field {
    name: String,
    kind: FieldKind,
    /// From `#[field(offset = n)]`.
    at: Option<usize>,
    offset: usize,
}

/// What a field of a [`Layout`] holds.
#[derive(Debug, Clone)]
#[non_exhaustive]
pub enum FieldKind {
    /// An integer of `size` bytes.
    Int { size: usize, signed: bool },
    /// A float of `size` bytes.
    Float { size: usize },
    /// One byte, true if it isn't zero.
    Bool,
    /// This many raw bytes.
    Bytes(usize),
    /// A pointer, of this pointer type.
    Pointer(RtType),
    /// Another struct, laid out inside.
    Struct(Layout),
}

impl FieldKind {
    /// A primitive type by name: `u32`, `f64`, `bool`, `ptr`.
    pub fn named(name: &str) -> Option<Self> {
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

    /// What a field of type `ty` holds, if that is a number, a bool or a
    /// pointer.
    pub fn from_rt_type(ty: &RtType) -> Option<Self> {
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
            PrimTy::Int(kind) => Self::named(kind.name()),
            // No fixed byte layout for these; `_` is avoided on purpose so a new
            // primitive forces a decision here.
            PrimTy::Str | PrimTy::Bytes | PrimTy::Map | PrimTy::Record | PrimTy::Type => None,
        }
    }

    /// Its size in bytes.
    pub fn size(&self) -> usize {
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

    /// The type a script reads it as; any type for a struct.
    pub fn to_rt_type(&self) -> RtType {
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

/// Where the bytes of a value are going, which decides the pointers that make
/// sense there.
#[derive(Clone, Copy)]
enum Target<'a> {
    /// A buffer, which can go anywhere.
    Buffer,
    Place(&'a Place),
}

impl Target<'_> {
    /// The address to store for `pointer`, or `None` if it means something
    /// else there. Null is the same everywhere.
    fn address_of(self, pointer: &Value) -> Option<u64> {
        let address = pointer.as_pointer()?.address;
        let is_there = match (self, pointer) {
            (Self::Buffer, _) => true,
            (Self::Place(place), Value::ForeignPtr(foreign)) => {
                place.memory().is_some_and(|memory| foreign.is_in(memory))
            }
            (Self::Place(place), _) => place.memory().is_none(),
        };
        (is_there || address == 0).then_some(address)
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
            if let FieldKind::Struct(inner) = &field.kind {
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

impl Field {
    pub fn name(&self) -> &str {
        &self.name
    }

    pub fn kind(&self) -> &FieldKind {
        &self.kind
    }

    /// Its distance in bytes from the start of the struct.
    pub fn offset(&self) -> usize {
        self.offset
    }
}

impl Layout {
    /// A layout with no fields, to add some to. Reading by it gives records.
    pub fn new(name: impl Into<String>) -> Self {
        Self(Arc::new(LayoutData::empty(name.into(), None)))
    }

    /// The layout with `name` added, at `offset` or else the next place
    /// that suits it. Fails if there is a field `name`, or it would overlap
    /// one.
    pub fn with_field(
        &self,
        name: &str,
        kind: FieldKind,
        offset: Option<usize>,
    ) -> RunResult<Self> {
        if self.0.fields.iter().any(|field| field.name == name) {
            return Err(RuntimeError::new(format!(
                "`{}` already has a field `{name}`",
                self.0.name
            )));
        }
        self.changed(|data| {
            data.fields.push(Field {
                name: name.to_owned(),
                kind,
                at: offset,
                offset: 0,
            });
        })
    }

    /// The layout with no padding between its fields, if `packed`.
    pub fn with_packed(&self, packed: bool) -> RunResult<Self> {
        self.changed(|data| data.packed = packed)
    }

    /// The layout with its fields' most significant byte first, if
    /// `big_endian`.
    pub fn with_big_endian(&self, big_endian: bool) -> RunResult<Self> {
        self.changed(|data| data.big_endian = big_endian)
    }

    /// The layout aligned to at least `align` bytes, a power of two.
    pub fn with_min_align(&self, align: usize) -> RunResult<Self> {
        if !align.is_power_of_two() {
            return Err(RuntimeError::new("alignments are powers of two"));
        }
        self.changed(|data| data.min_align = align)
    }

    fn changed(&self, change: impl FnOnce(&mut LayoutData)) -> RunResult<Self> {
        let mut data = LayoutData::clone(&self.0);
        change(&mut data);
        data.compute()
    }

    pub fn name(&self) -> &str {
        &self.0.name
    }

    /// The size in bytes, padding at the end included.
    pub fn size(&self) -> usize {
        self.0.size
    }

    pub fn align(&self) -> usize {
        self.0.align
    }

    pub fn is_big_endian(&self) -> bool {
        self.0.big_endian
    }

    /// The fields, in the order they were added.
    pub fn fields(&self) -> &[Field] {
        &self.0.fields
    }

    pub fn field(&self, name: &str) -> RunResult<&Field> {
        self.0
            .fields
            .iter()
            .find(|field| field.name == name)
            .ok_or_else(|| RuntimeError::new(format!("`{}` has no field `{name}`", self.0.name)))
    }

    /// The value at `offset` in `data`: a struct if the layout came from
    /// one, or else a record.
    pub fn read(&self, data: &[u8], offset: usize) -> RunResult<Value> {
        self.read_from(data, offset, None)
    }

    /// [`read`](Self::read), for `data` copied out of `memory`: a pointer in
    /// it points into that too.
    fn read_from(
        &self,
        data: &[u8],
        offset: usize,
        memory: Option<&Arc<dyn Memory>>,
    ) -> RunResult<Value> {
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
            .map(|field| self.read_field(field, data, offset + field.offset, memory))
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

    fn read_field(
        &self,
        field: &Field,
        data: &[u8],
        at: usize,
        memory: Option<&Arc<dyn Memory>>,
    ) -> RunResult<Value> {
        let raw = &data[at..at + field.kind.size()];
        Ok(match &field.kind {
            FieldKind::Int { signed, .. } => {
                Value::Int(read_int(self.integer(raw), raw.len(), *signed))
            }
            FieldKind::Pointer(ty) => {
                let pointee = match ty {
                    RtType::Ptr(pointee) => Pointee::of(pointee),
                    _ => Pointee::Unknown,
                };
                let pointer = Pointer::untyped(self.integer(raw)).typed(pointee);
                match memory {
                    None => Value::Ptr(pointer),
                    Some(memory) => {
                        let start = ForeignPtr::new(0, Arc::clone(memory));
                        Value::ForeignPtr(start.with_pointer(pointer).into())
                    }
                }
            }
            FieldKind::Float { size } => {
                let mut raw = raw.to_vec();
                if self.0.big_endian {
                    raw.reverse();
                }
                Value::Float(match size {
                    4 => FloatValue::F32(f32::from_le_bytes(raw.try_into().unwrap_or_default())),
                    _ => FloatValue::F64(f64::from_le_bytes(raw.try_into().unwrap_or_default())),
                })
            }
            FieldKind::Bool => Value::Bool(raw[0] != 0),
            FieldKind::Bytes(_) => Value::bytes(raw.to_vec()),
            FieldKind::Struct(layout) => layout.read_from(data, at, memory)?,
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
    pub fn write(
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
            if let FieldKind::Struct(layout) = &field.kind {
                layout.write(cx, data, at, &field_value)?;
                continue;
            }
            let raw = self.encode(field, &field_value, Target::Buffer, |value| {
                cx.describe_type(value)
            })?;
            data[at..at + raw.len()].copy_from_slice(&raw);
        }
        Ok(())
    }

    /// The bytes of `value` as `field`, which is not a struct, to go in
    /// `target`. `describe` names the type of a value that isn't one of the
    /// field's.
    fn encode(
        &self,
        field: &Field,
        value: &Value,
        target: Target<'_>,
        describe: impl FnOnce(&Value) -> String,
    ) -> RunResult<Vec<u8>> {
        Ok(match (&field.kind, value) {
            (FieldKind::Int { size, signed }, Value::Int(i)) => {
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
            (FieldKind::Float { size: 4 }, Value::Float(f)) => {
                self.ordered(&f.as_f32().to_le_bytes())
            }
            (FieldKind::Float { .. }, Value::Float(f)) => self.ordered(&f.as_f64().to_le_bytes()),
            (FieldKind::Bool, &Value::Bool(b)) => vec![b.into()],
            (FieldKind::Pointer(_), Value::Ptr(_) | Value::ForeignPtr(_)) => {
                let address = target.address_of(value).ok_or_else(|| {
                    RuntimeError::new(format!(
                        "field `{}` can't hold a pointer into other memory than its own",
                        field.name
                    ))
                })?;
                self.ordered(&address.to_le_bytes())
            }
            (FieldKind::Bytes(len), Value::Bytes(bytes)) => {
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
fn read_int(value: u64, size: usize, signed: bool) -> IntValue {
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

fn int_fits(i: &IntValue, size: usize, signed: bool) -> bool {
    let v = i.to_i128();
    let bits = size as u32 * 8;
    match (signed, bits) {
        (true, 64) => v >= i64::MIN as i128 && v <= i64::MAX as i128,
        (true, _) => v >= -(1i128 << (bits - 1)) && v < (1i128 << (bits - 1)),
        (false, 64) => v >= 0 && v <= u64::MAX as i128,
        (false, _) => v >= 0 && v < (1i128 << bits),
    }
}
