//! Calling a method through the runtime's reflective invoke: argument
//! storage, the call, and the result as a script value.

use std::ffi::c_void;

use hao_il2cpp_runtime::{self as rt, Il2Cpp};
use xur_runtime::convert::{ConvertCx, into_value};
use xur_runtime::{RuntimeError, Value};

use super::rt_err;
use super::scalar::{Scalar, Storage, storage_of};
use super::types::XurUnityObject;

/// How one parameter of an invoked method takes its argument.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct ParameterStorage {
    /// How a value of the parameter's type is stored.
    pub(super) storage: Storage,
    /// Whether it is a `ref`/`out`/`in` parameter, taking a pointer to the
    /// value.
    pub(super) by_reference: bool,
}

/// One argument of a reflective invoke: a slot of the value storage, or an
/// object pointer passed as is.
#[derive(Debug, Clone, Copy)]
enum Argument {
    Stored(usize),
    Object(*mut c_void),
}

/// The arguments of a reflective invoke. The invoke takes one pointer per
/// argument: to the value for a value type, the object itself for a
/// reference type. The values live in `storage`, which is complete before
/// any pointer into it is taken.
#[derive(Debug)]
pub(super) struct InvokeArguments {
    storage: Vec<u64>,
    arguments: Vec<Argument>,
}

impl InvokeArguments {
    /// Marshals `values` for parameters stored as `parameters` say.
    /// `object_pointer` gives the address of a script value that is an
    /// object. A count mismatch, or a value of the wrong kind for its
    /// parameter, is an error.
    pub(super) fn marshal(
        parameters: &[ParameterStorage],
        values: &[Value],
        object_pointer: impl Fn(&Value) -> Option<*mut c_void>,
    ) -> Result<Self, RuntimeError> {
        if parameters.len() != values.len() {
            return Err(RuntimeError::new(format!(
                "the method takes {} argument(s), got {}",
                parameters.len(),
                values.len()
            )));
        }
        let mut storage = Vec::with_capacity(values.len());
        let mut arguments = Vec::with_capacity(values.len());
        for (index, (parameter, value)) in parameters.iter().zip(values).enumerate() {
            let wrong_kind = |e: RuntimeError| {
                RuntimeError::new(format!("argument {}: {}", index + 1, e.message()))
            };
            let object = || {
                object_pointer(value).ok_or_else(|| {
                    RuntimeError::new(format!("argument {}: expected an Object", index + 1))
                })
            };
            let bits = match parameter.storage {
                Storage::Scalar(scalar) => scalar.encode(value).map_err(wrong_kind)?,
                // A struct is passed as its first 64 bits, from an integer.
                Storage::Struct => Scalar::U64.encode(value).map_err(wrong_kind)?,
                Storage::Reference if parameter.by_reference => object()? as u64,
                Storage::Reference => {
                    arguments.push(Argument::Object(object()?));
                    continue;
                }
                Storage::Void => {
                    return Err(RuntimeError::new(format!(
                        "argument {}: a parameter cannot be void",
                        index + 1
                    )));
                }
            };
            arguments.push(Argument::Stored(storage.len()));
            storage.push(bits);
        }
        Ok(Self { storage, arguments })
    }

    /// The pointer the invoke takes for each argument. They point into
    /// `self`, which must outlive their use and not be moved meanwhile.
    pub(super) fn pointers(&mut self) -> Vec<*mut c_void> {
        let storage = self.storage.as_mut_ptr();
        self.arguments
            .iter()
            .map(|argument| match *argument {
                // SAFETY: `slot` indexes `storage`, which is no longer grown.
                Argument::Stored(slot) => unsafe { storage.add(slot) }.cast(),
                Argument::Object(object) => object,
            })
            .collect()
    }
}

/// How each parameter of `method` takes its argument.
fn parameter_storage(
    il2cpp: &'static Il2Cpp,
    method: &rt::Method,
) -> Result<Vec<ParameterStorage>, RuntimeError> {
    let api = il2cpp.api();
    (0..method.parameter_count())
        .map(|index| {
            // SAFETY: `index` is below the method's parameter count.
            let parameter_type = unsafe { (api.il2cpp_method_get_param)(method.as_ptr(), index) };
            Ok(ParameterStorage {
                storage: storage_of(il2cpp, parameter_type)?,
                // SAFETY: `parameter_type` is the parameter's `Il2CppType*`.
                by_reference: unsafe { (api.il2cpp_type_is_byref)(parameter_type) },
            })
        })
        .collect()
}

/// Invokes `method` on `this` (null for a static method) with `call_args`,
/// on the calling thread. A managed exception is an error.
pub(super) fn do_invoke(
    cx: &dyn ConvertCx,
    method: rt::Method,
    this: rt::Object,
    call_args: &[Value],
) -> Result<Value, RuntimeError> {
    super::method::ensure_thread_attached();
    let il2cpp = Il2Cpp::loaded().map_err(rt_err)?;

    let parameters = parameter_storage(il2cpp, &method)?;
    let mut arguments = InvokeArguments::marshal(&parameters, call_args, |value| match value {
        Value::Native(native) => native.with(|o: &XurUnityObject| o.obj().as_ptr()),
        _ => None,
    })?;
    let mut pointers = arguments.pointers();
    // SAFETY: the script vouches `this` is an instance of the method's class
    // (or null for a static method); each pointer is to a value stored with
    // its parameter's width, or the object the parameter takes, and
    // `arguments` outlives the call.
    let result = unsafe { method.runtime_invoke(this, &mut pointers) }.map_err(rt_err)?;
    drop(arguments);

    if result.is_null() {
        return into_value(cx, XurUnityObject::from_obj(rt::Object::NULL));
    }
    // SAFETY: `method` is a `MethodInfo*` of the loaded runtime.
    let return_type = unsafe { (il2cpp.api().il2cpp_method_get_return_type)(method.as_ptr()) };
    let scalar = match storage_of(il2cpp, return_type)? {
        Storage::Void => return Ok(Value::Unit),
        Storage::Reference => return into_value(cx, XurUnityObject::from_obj(result)),
        Storage::Scalar(scalar) => scalar,
        // A struct result is read as its first 32-bit member.
        Storage::Struct => Scalar::I32,
    };
    // SAFETY: a value-type result comes back boxed; unboxing gives a pointer
    // to its value, which is at least as wide as its type's scalar.
    let bits = unsafe {
        let value = (il2cpp.api().il2cpp_object_unbox)(result.as_ptr());
        scalar.read_from(value)
    };
    Ok(scalar.decode(bits))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn scalar(scalar: Scalar) -> ParameterStorage {
        ParameterStorage {
            storage: Storage::Scalar(scalar),
            by_reference: false,
        }
    }

    fn no_objects(_: &Value) -> Option<*mut c_void> {
        None
    }

    #[test]
    fn every_argument_pointer_reads_its_own_value_however_many_there_are() {
        // More arguments than a vector's first allocation holds: a pointer
        // taken while the storage still grows would dangle.
        let parameters = vec![scalar(Scalar::I64); 40];
        let values: Vec<Value> = (0..40).map(|n| Value::int(n * 3 + 1)).collect();
        let mut arguments = InvokeArguments::marshal(&parameters, &values, no_objects).unwrap();
        let pointers = arguments.pointers();
        for (index, pointer) in pointers.iter().enumerate() {
            // SAFETY: each pointer is into `arguments`, alive here.
            let read = unsafe { *pointer.cast::<i64>() };
            assert_eq!(read, index as i64 * 3 + 1);
        }
    }

    #[test]
    fn a_float_parameter_gets_a_float_of_its_width() {
        let parameters = [scalar(Scalar::F32), scalar(Scalar::F64), scalar(Scalar::U8)];
        let values = [Value::float(1.25), Value::float(-2.5), Value::int(7)];
        let mut arguments = InvokeArguments::marshal(&parameters, &values, no_objects).unwrap();
        let pointers = arguments.pointers();
        // SAFETY: the pointers are into `arguments`, alive here.
        unsafe {
            assert_eq!(*pointers[0].cast::<f32>(), 1.25);
            assert_eq!(*pointers[1].cast::<f64>(), -2.5);
            assert_eq!(*pointers[2].cast::<u8>(), 7);
        }
    }

    #[test]
    fn an_object_is_passed_as_itself_and_by_reference_as_a_pointer_to_it() {
        let object = 0x1000 as *mut c_void;
        let reference = |by_reference| ParameterStorage {
            storage: Storage::Reference,
            by_reference,
        };
        let values = [Value::Unit, Value::Unit];
        let mut arguments =
            InvokeArguments::marshal(&[reference(false), reference(true)], &values, |_| {
                Some(object)
            })
            .unwrap();
        let pointers = arguments.pointers();
        assert_eq!(pointers[0], object);
        // SAFETY: the second pointer is into `arguments`, alive here.
        assert_eq!(unsafe { *pointers[1].cast::<*mut c_void>() }, object);
    }

    #[test]
    fn a_value_of_the_wrong_kind_or_count_is_an_error_not_null() {
        let wrong_kind =
            InvokeArguments::marshal(&[scalar(Scalar::I32)], &[Value::str("x")], no_objects);
        assert!(wrong_kind.unwrap_err().message().contains("argument 1"));
        let not_an_object = InvokeArguments::marshal(
            &[ParameterStorage {
                storage: Storage::Reference,
                by_reference: false,
            }],
            &[Value::int(3)],
            no_objects,
        );
        assert!(
            not_an_object
                .unwrap_err()
                .message()
                .contains("expected an Object")
        );
        let too_few = InvokeArguments::marshal(&[scalar(Scalar::I32)], &[], no_objects);
        assert!(too_few.is_err());
    }
}
