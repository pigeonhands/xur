//! Calling a method through the runtime's reflective invoke: a script's
//! arguments as the method's, the call, and the result as a script value.

use hao_il2cpp_runtime::{self as rt, InvokeValue, NativeKind};
use hooking::native::{StructValue, Type, Value as NativeValue};
use xur_runtime::convert::{ConvertCx, into_value};
use xur_runtime::{RuntimeError, Value};

use super::native_value::{self, first_bits};
use super::rt_err;
use super::types::XurUnityObject;

/// What a parameter takes: a value of a type, or for a `ref`, `out` or `in`
/// parameter the address of one.
#[derive(Debug, Clone, PartialEq)]
struct ParameterType {
    native_type: Type,
    kind: NativeKind,
    by_reference: bool,
}

impl ParameterType {
    /// The types of the parameters `method` declares.
    fn all_of(method: &rt::Method) -> rt::Result<Vec<Self>> {
        // `this` is not a declared one.
        let declared = method
            .native_arguments()?
            .into_iter()
            .skip(usize::from(method.is_instance()));
        (0..)
            .zip(declared)
            .map(|(index, passed)| {
                let behind = method.by_ref_parameter_type(index)?;
                let by_reference = behind.is_some();
                let (native_type, kind) = behind.unwrap_or((passed.native_type, passed.kind));
                Ok(Self {
                    native_type,
                    kind,
                    by_reference,
                })
            })
            .collect()
    }
}

/// The arguments of one invoke, and the variables that those passed by
/// reference are the addresses of.
#[derive(Debug, Default)]
struct InvokeArguments {
    values: Vec<InvokeValue>,
    /// Words, for an alignment that suits any value.
    variables: Vec<Vec<u128>>,
}

impl InvokeArguments {
    /// Marshals `values` for `parameters`. `object_of` gives a script value
    /// that is an object as one. A count mismatch, or a value of the wrong
    /// kind for its parameter, is an error.
    fn marshal(
        parameters: &[ParameterType],
        values: &[Value],
        object_of: impl Fn(&Value) -> Option<rt::Object>,
    ) -> Result<Self, RuntimeError> {
        if parameters.len() != values.len() {
            return Err(RuntimeError::new(format!(
                "the method takes {} argument(s), got {}",
                parameters.len(),
                values.len()
            )));
        }
        let mut marshalled = Self::default();
        for (index, (parameter, value)) in parameters.iter().zip(values).enumerate() {
            marshalled
                .push(parameter, value, &object_of)
                .map_err(|error| {
                    RuntimeError::new(format!("argument {}: {}", index + 1, error.message()))
                })?;
        }
        Ok(marshalled)
    }

    fn push(
        &mut self,
        parameter: &ParameterType,
        value: &Value,
        object_of: impl Fn(&Value) -> Option<rt::Object>,
    ) -> Result<(), RuntimeError> {
        let native_type = &parameter.native_type;
        let argument = match parameter.kind {
            NativeKind::Object => {
                let object =
                    object_of(value).ok_or_else(|| RuntimeError::new("expected an Object"))?;
                if !parameter.by_reference {
                    self.values.push(object.into());
                    return Ok(());
                }
                NativeValue::Ptr(object.as_ptr())
            }
            NativeKind::Struct => native_value::struct_argument(value, native_type)?,
            NativeKind::Boolean
            | NativeKind::Integer
            | NativeKind::Float
            | NativeKind::Address
            | NativeKind::Nothing => native_value::number(value, native_type, parameter.kind)?,
        };
        let argument = if parameter.by_reference {
            NativeValue::Ptr(self.variable(&argument))
        } else {
            argument
        };
        self.values.push(argument.into());
        Ok(())
    }

    /// The address of a new variable that holds `value`. It stays there for
    /// as long as `self` lives.
    fn variable(&mut self, value: &NativeValue) -> rt::Ptr {
        let words = value.ty().size().div_ceil(size_of::<u128>()).max(1);
        let mut variable = vec![0u128; words];
        let address = variable.as_mut_ptr().cast();
        // SAFETY: the variable has room for the value.
        unsafe { value.write_to(address) };
        self.variables.push(variable);
        address
    }
}

/// Invokes `method` on `this` (null for a static method) with `call_args`,
/// on the calling thread. A managed exception is an error.
pub(super) fn do_invoke(
    cx: &dyn ConvertCx,
    method: rt::Method,
    this: rt::Object,
    call_args: &[Value],
) -> Result<Value, RuntimeError> {
    let il2cpp = super::started::attached_runtime().map_err(RuntimeError::new)?;
    let parameters = ParameterType::all_of(&method).map_err(rt_err)?;
    let arguments = InvokeArguments::marshal(&parameters, call_args, |value| match value {
        Value::Native(native) => native.with(|object: &XurUnityObject| object.obj()),
        _ => None,
    })?;
    // SAFETY: the script vouches `this` is an instance of the method's class
    // and each object one of its parameter's type; the script's values keep
    // them alive, and `arguments` its variables.
    let result = unsafe { method.invoke_values(Some(this), &arguments.values) };
    drop(arguments.variables);
    let result = match result.map_err(rt_err)? {
        InvokeValue::Object(object) => {
            return into_value(cx, XurUnityObject::from_obj(object));
        }
        // What a script has always been given for a `void` method.
        InvokeValue::Native(NativeValue::Void) => {
            return into_value(cx, XurUnityObject::NULL);
        }
        InvokeValue::Native(result) => result,
    };
    if let NativeValue::Struct(result) = &result {
        // SAFETY: the method's own return type.
        let class = unsafe {
            let return_type = (il2cpp.api().il2cpp_method_get_return_type)(method.as_ptr());
            il2cpp.class_from_type(return_type)
        };
        if let Some(class) = class
            && class.namespace() == "System"
            && class.name() == "Nullable`1"
        {
            let layout = class.value_layout().map_err(rt_err)?;
            return match value_in_nullable(result, &layout) {
                Some(value) => Ok(Value::Int(first_bits(value).into())),
                None => into_value(cx, XurUnityObject::NULL),
            };
        }
    }
    let kind = method.native_return().map_err(rt_err)?.kind;
    native_value::to_script(cx, &result, kind)
}

/// The bytes of the value in `nullable`, a `Nullable<T>` laid out as
/// `layout`, or `None` when it has none.
fn value_in_nullable<'a>(nullable: &'a StructValue, layout: &rt::ValueLayout) -> Option<&'a [u8]> {
    let (value, has_value): (Vec<_>, Vec<_>) = layout
        .fields
        .iter()
        .partition(|field| field.name == "value");
    let bytes_of = |field: &rt::ValueField| {
        nullable
            .bytes()
            .get(field.offset..field.offset + field.size)
    };
    let has_value = has_value.first().and_then(|field| bytes_of(field))?;
    if has_value.iter().all(|&byte| byte == 0) {
        return None;
    }
    value.first().and_then(|field| bytes_of(field))
}

#[cfg(test)]
mod tests {
    use hooking::native::Struct;

    use super::*;

    fn parameter(native_type: Type, kind: NativeKind) -> ParameterType {
        ParameterType {
            native_type,
            kind,
            by_reference: false,
        }
    }

    fn by_reference(native_type: Type, kind: NativeKind) -> ParameterType {
        ParameterType {
            by_reference: true,
            ..parameter(native_type, kind)
        }
    }

    fn no_objects(_: &Value) -> Option<rt::Object> {
        None
    }

    fn address_in(argument: &InvokeValue) -> rt::Ptr {
        match argument {
            InvokeValue::Native(NativeValue::Ptr(address)) => *address,
            other => panic!("not an address: {other:?}"),
        }
    }

    #[test]
    fn an_argument_has_the_type_of_its_parameter() {
        let parameters = [
            parameter(Type::F32, NativeKind::Float),
            parameter(Type::F64, NativeKind::Float),
            parameter(Type::U8, NativeKind::Integer),
            parameter(Type::U8, NativeKind::Boolean),
        ];
        let values = [
            Value::float(1.25),
            Value::float(-2.5),
            Value::int(7),
            Value::Bool(true),
        ];
        let arguments = InvokeArguments::marshal(&parameters, &values, no_objects).unwrap();
        let expected = [
            NativeValue::F32(1.25),
            NativeValue::F64(-2.5),
            NativeValue::U8(7),
            NativeValue::U8(1),
        ];
        assert_eq!(arguments.values, expected.map(InvokeValue::from));
    }

    #[test]
    fn each_argument_by_reference_has_a_variable_of_its_own_however_many_there_are() {
        let parameters = vec![by_reference(Type::I64, NativeKind::Integer); 40];
        let values: Vec<Value> = (0..40).map(|n| Value::int(n * 3 + 1)).collect();
        let arguments = InvokeArguments::marshal(&parameters, &values, no_objects).unwrap();
        for (index, argument) in arguments.values.iter().enumerate() {
            // SAFETY: each address is of a variable of `arguments`, alive here.
            let read = unsafe { *address_in(argument).cast::<i64>() };
            assert_eq!(read, index as i64 * 3 + 1);
        }
    }

    #[test]
    fn a_struct_by_reference_has_room_for_all_of_it() {
        let matrix = Type::from(Struct::builder().fields(vec![Type::F32; 16]).build());
        let parameters = [by_reference(matrix.clone(), NativeKind::Struct)];
        let arguments =
            InvokeArguments::marshal(&parameters, &[Value::int(5)], no_objects).unwrap();
        assert!(size_of_val(&arguments.variables[0][..]) >= matrix.size());
        // SAFETY: the variable is a matrix, and `arguments` is alive here.
        let read = unsafe { *address_in(&arguments.values[0]).cast::<[u32; 16]>() };
        assert_eq!(read[0], 5);
        assert_eq!(read[1..], [0; 15]);
    }

    #[test]
    fn an_object_is_passed_as_itself_and_by_reference_as_a_variable_with_it() {
        let address = 0x1000 as rt::Ptr;
        // SAFETY: the object is never used as one.
        let object = unsafe { rt::Object::from_ptr(address) };
        let arguments = InvokeArguments::marshal(
            &[
                parameter(Type::Pointer, NativeKind::Object),
                by_reference(Type::Pointer, NativeKind::Object),
            ],
            &[Value::Unit, Value::Unit],
            |_| Some(object),
        )
        .unwrap();
        assert_eq!(arguments.values[0], InvokeValue::Object(object));
        let variable = address_in(&arguments.values[1]);
        // SAFETY: the variable is one of `arguments`, alive here.
        assert_eq!(unsafe { *variable.cast::<rt::Ptr>() }, address);
    }

    #[test]
    fn a_value_of_the_wrong_kind_or_count_is_an_error_not_null() {
        let int = [parameter(Type::I32, NativeKind::Integer)];
        let wrong_kind = InvokeArguments::marshal(&int, &[Value::str("x")], no_objects);
        assert!(wrong_kind.unwrap_err().message().contains("argument 1"));
        let object = [parameter(Type::Pointer, NativeKind::Object)];
        let not_an_object = InvokeArguments::marshal(&object, &[Value::int(3)], no_objects);
        assert_eq!(
            not_an_object.unwrap_err().message(),
            "argument 1: expected an Object"
        );
        assert!(InvokeArguments::marshal(&int, &[], no_objects).is_err());
    }

    #[test]
    fn a_nullable_is_its_value_or_nothing() {
        let layout = |has_value: usize, value: usize| {
            let field = |name: &str, offset, native_type: Type| rt::ValueField {
                name: name.to_owned(),
                offset,
                size: native_type.size(),
                native_type,
            };
            let struct_type = Struct::builder()
                .field_at(has_value, Type::U8)
                .field_at(value, Type::I32)
                .build();
            let layout = rt::ValueLayout {
                size: 8,
                alignment: 4,
                fields: vec![
                    field("hasValue", has_value, Type::U8),
                    field("value", value, Type::I32),
                ],
                native_type: Type::from(struct_type.clone()),
            };
            (struct_type, layout)
        };
        let (struct_type, flag_first) = layout(0, 4);
        let five = StructValue::new(struct_type.clone(), vec![1, 0, 0, 0, 5, 0, 0, 0]).unwrap();
        let read = value_in_nullable(&five, &flag_first).map(first_bits);
        assert_eq!(read, Some(5));
        let none = StructValue::zeroed(struct_type);
        assert_eq!(value_in_nullable(&none, &flag_first), None);
        let (struct_type, value_first) = layout(4, 0);
        let six = StructValue::new(struct_type, vec![6, 0, 0, 0, 1, 0, 0, 0]).unwrap();
        let read = value_in_nullable(&six, &value_first).map(first_bits);
        assert_eq!(read, Some(6));
    }
}
