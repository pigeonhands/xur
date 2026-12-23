//! A method's native signature, from its metadata: the C type compiled code
//! passes each managed type as, and the C function a method is compiled to.
//!
//! A compiled method is a plain C function in the platform's convention: the
//! instance (`this`) first for an instance method, then the declared
//! parameters, then a trailing `MethodInfo*`. A reference type is a pointer,
//! a primitive its C integer or float, an enum its underlying integer, and
//! any other value type a struct with the fields of its class, which the
//! convention passes in registers or on the stack by its layout.

use std::ffi::c_void;

use hao_il2cpp_runtime::{self as rt, Il2Cpp, element};
use hooking::native::{CallConv, Signature, Type};
#[cfg(test)]
use hooking::native::{DataModel, Struct};

/// What a hook callback sees a value of a managed type as.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Kind {
    /// `void`: no value.
    Nothing,
    /// `bool`.
    Bool,
    /// An integer or `char`, or an enum, by its underlying integer.
    Integer,
    /// `float` or `double`.
    Float,
    /// A raw address, as an integer: a pointer, a function pointer, a
    /// `ref`/`out` parameter, or a value of a generic parameter's type.
    Address,
    /// A reference to a managed object.
    Object,
    /// A struct by value, as its bytes.
    Struct,
}

/// A managed type as compiled code passes its values.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct ManagedType {
    /// The C type of a value.
    pub(super) native: Type,
    /// What a hook callback sees a value as.
    pub(super) kind: Kind,
}

impl ManagedType {
    fn new(native: Type, kind: Kind) -> Self {
        Self { native, kind }
    }

    /// The type of the `Il2CppTypeEnum` value `element`. `by_reference` is
    /// whether it is a `ref`/`out`/`in` parameter's. `value_layout` is, for
    /// a value type (`VALUETYPE`, or a `GENERICINST` of a struct), the C
    /// type of its values: the underlying integer of an enum, else a struct
    /// of its fields.
    ///
    /// Fails for an element type no method signature has, and for a value
    /// type without its layout.
    pub(super) fn of_element(
        element: i32,
        by_reference: bool,
        value_layout: Option<Type>,
    ) -> Result<Self, String> {
        if by_reference {
            return Ok(Self::new(Type::Pointer, Kind::Address));
        }
        let integer = |native| Ok(Self::new(native, Kind::Integer));
        match element {
            element::VOID => Ok(Self::new(Type::Void, Kind::Nothing)),
            element::BOOLEAN => Ok(Self::new(Type::U8, Kind::Bool)),
            element::CHAR | element::U2 => integer(Type::U16),
            element::I1 => integer(Type::I8),
            element::U1 => integer(Type::U8),
            element::I2 => integer(Type::I16),
            element::I4 => integer(Type::I32),
            element::U4 => integer(Type::U32),
            element::I8 => integer(Type::I64),
            element::U8 => integer(Type::U64),
            element::I => integer(Type::isize()),
            element::U => integer(Type::usize()),
            element::R4 => Ok(Self::new(Type::F32, Kind::Float)),
            element::R8 => Ok(Self::new(Type::F64, Kind::Float)),
            element::PTR | element::FNPTR | element::VAR | element::MVAR => {
                Ok(Self::new(Type::Pointer, Kind::Address))
            }
            element::STRING
            | element::CLASS
            | element::OBJECT
            | element::SZARRAY
            | element::ARRAY => Ok(Self::new(Type::Pointer, Kind::Object)),
            element::VALUETYPE | element::GENERICINST => match value_layout {
                Some(layout @ Type::Struct(_)) => Ok(Self::new(layout, Kind::Struct)),
                Some(underlying) if underlying.is_integer() => integer(underlying),
                Some(other) => Err(format!("a value type can't be laid out as `{other}`")),
                // A generic instance of a class.
                None if element == element::GENERICINST => {
                    Ok(Self::new(Type::Pointer, Kind::Object))
                }
                None => Err("a value type whose fields can't be laid out".to_owned()),
            },
            // `TypedReference`, and the element types that never reach a
            // signature (modifiers, sentinels, internal markers).
            other => Err(format!("element type {other:#x} has no C type")),
        }
    }
}

/// A method, as its metadata describes it.
#[derive(Debug, Clone)]
pub(super) struct MethodDescription {
    /// The managed signature, for display.
    pub(super) signature: String,
    /// Whether the method takes an instance (`this`) first.
    pub(super) is_instance: bool,
    /// The declared parameters, each with its name.
    pub(super) parameters: Vec<(String, ManagedType)>,
    /// The return type.
    pub(super) return_type: ManagedType,
}

impl MethodDescription {
    /// The arguments compiled code takes that a hook callback sees: `this`
    /// (for an instance method), then the declared parameters.
    pub(super) fn arguments(&self) -> Vec<(String, ManagedType)> {
        let this = self.is_instance.then(|| {
            (
                "this".to_owned(),
                ManagedType::new(Type::Pointer, Kind::Object),
            )
        });
        this.into_iter()
            .chain(self.parameters.iter().cloned())
            .collect()
    }

    /// The signature of the method's compiled code under `convention`: the
    /// [`arguments`](Self::arguments), then the `MethodInfo*` every method
    /// takes last.
    pub(super) fn native_signature(&self, convention: CallConv) -> Result<Signature, String> {
        Signature::builder()
            .conv(convention)
            .args(self.arguments().into_iter().map(|(_, ty)| ty.native))
            .arg(Type::Pointer)
            .ret(self.return_type.native.clone())
            .build()
            .map_err(|e| e.to_string())
    }

    /// `method`, read from the runtime's metadata. Fails, naming the
    /// parameter, if a type has no C type here.
    pub(super) fn of(method: &rt::Method) -> Result<Self, String> {
        let il2cpp = Il2Cpp::get().ok_or("il2cpp not loaded")?;
        let api = il2cpp.api();
        let parameters = (0..method.parameter_count())
            .map(|index| {
                let name = method.parameter_name(index);
                // SAFETY: `index` is below the method's parameter count.
                let parameter = unsafe { (api.il2cpp_method_get_param)(method.as_ptr(), index) };
                let ty = managed_type(il2cpp, parameter)
                    .map_err(|why| format!("parameter `{name}`: {why}"))?;
                Ok((name, ty))
            })
            .collect::<Result<Vec<_>, String>>()?;
        // SAFETY: the method is one the runtime gave.
        let returned = unsafe { (api.il2cpp_method_get_return_type)(method.as_ptr()) };
        let return_type =
            managed_type(il2cpp, returned).map_err(|why| format!("return type: {why}"))?;
        Ok(Self {
            signature: method.signature(),
            is_instance: method.is_instance(),
            parameters,
            return_type,
        })
    }
}

/// The type of `il2cpp_type` (an `Il2CppType*`). A value type's C type is
/// the layout the runtime's own description of its class gives.
fn managed_type(il2cpp: &Il2Cpp, il2cpp_type: *mut c_void) -> Result<ManagedType, String> {
    let api = il2cpp.api();
    if il2cpp_type.is_null() {
        return Err("it has no type".to_owned());
    }
    // SAFETY (each call): `il2cpp_type` is a type the runtime gave, and the
    // class of a type is asked of the runtime before it is used.
    let (element, by_reference) = unsafe {
        (
            (api.il2cpp_type_get_type)(il2cpp_type),
            (api.il2cpp_type_is_byref)(il2cpp_type),
        )
    };
    let is_value_type = || {
        // SAFETY: as above.
        let class = unsafe { (api.il2cpp_class_from_type)(il2cpp_type) };
        // SAFETY: the class is checked for null before it is asked about.
        !class.is_null()
            && (element == element::VALUETYPE || unsafe { (api.il2cpp_class_is_valuetype)(class) })
    };
    let value_layout = match element {
        element::VALUETYPE | element::GENERICINST if !by_reference && is_value_type() => {
            // SAFETY: `il2cpp_type` is a type the runtime gave.
            Some(unsafe { il2cpp.native_type(il2cpp_type) }.map_err(|e| e.to_string())?)
        }
        _ => None,
    };
    ManagedType::of_element(element, by_reference, value_layout)
}

/// A struct of `fields` (offset and type each) that is `size` bytes long,
/// for a test to describe a value type with.
///
/// A managed struct declared larger than its fields (an explicit size, or no
/// fields at all) is compiled to a union with a byte array of that size,
/// which the bytes added here stand for: one in each eight bytes, as that is
/// what the calling conventions classify by.
#[cfg(test)]
pub(super) fn struct_of(fields: &[(usize, Type)], size: usize) -> Struct {
    let build = |padded: bool| {
        let mut builder = Struct::builder();
        for (offset, field_type) in fields {
            builder = builder.field_at(*offset, field_type.clone());
        }
        if padded {
            for offset in (0..size).step_by(8) {
                builder = builder.field_at(offset, Type::U8);
            }
            if !(size - 1).is_multiple_of(8) {
                builder = builder.field_at(size - 1, Type::U8);
            }
        }
        builder.build()
    };
    let plain = build(false);
    if size > 0 && plain.layout(DataModel::host()).size < size {
        build(true)
    } else {
        plain
    }
}

#[cfg(test)]
mod tests;
