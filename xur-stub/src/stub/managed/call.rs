//! Calls of a managed method with a script's arguments.
//!
//! An argument is an integer or an object. Script text is passed as a
//! managed string made for the call, an object like any other from then on.
//! A script object is a GC handle, not an address: [`Runtime::call_managed`]
//! reads the object out of it inside the runtime, whichever way it makes the
//! call, and catches what the method throws.
//!
//! A result that is an object comes back rooted in a handle, and a string as
//! a copy, both made before the thread leaves managed code.

use hao_runtime::{
    CallTarget, HandleCallArgument, HandleCallResult, HandleCallResultKind, ObjectHandle, Runtime,
    SharedObjectHandle,
};
use xur_runtime::{RuntimeError, Value};

use super::object::{self, ObjectValue};
use crate::stub::native_hook::managed_method::ManagedMethod;

/// One argument of a call, marshalled from a script value.
#[derive(Debug)]
enum Argument {
    /// An integer, a boolean, half of a decimal or a null reference: one
    /// 64-bit slot.
    Integer(u64),
    /// An object, read out of its handle when the call is made.
    Object(SharedObjectHandle),
    /// A null object as the first argument: the call's instance.
    NullInstance,
}

/// A call's arguments, marshalled from script values, in order.
#[derive(Default)]
pub(crate) struct Arguments {
    arguments: Vec<Argument>,
    /// The method the call is of, when the script found it by name and did
    /// not ask for a call of its address alone.
    method: Option<&'static ManagedMethod>,
}

/// Why a call failed.
#[derive(Debug)]
pub(crate) enum CallError {
    /// The runtime's word: what the method threw, or why the call could
    /// not be made.
    Runtime(hao_runtime::Error),
    /// The script's arguments are not a call's, or no runtime is attached.
    Script(RuntimeError),
}

impl From<hao_runtime::Error> for CallError {
    fn from(error: hao_runtime::Error) -> Self {
        Self::Runtime(error)
    }
}

impl From<RuntimeError> for CallError {
    fn from(error: RuntimeError) -> Self {
        Self::Script(error)
    }
}

impl From<CallError> for RuntimeError {
    fn from(error: CallError) -> Self {
        match error {
            CallError::Runtime(error) => RuntimeError::new(error.to_string()),
            CallError::Script(error) => error,
        }
    }
}

impl From<CallError> for super::Error {
    fn from(error: CallError) -> Self {
        match error {
            CallError::Runtime(error) => error.into(),
            CallError::Script(error) => super::Error::Clr(error.message().to_owned()),
        }
    }
}

fn runtime() -> Result<&'static Runtime, RuntimeError> {
    if !cfg!(target_arch = "x86_64") {
        return Err(RuntimeError::new("calls are only supported on x86_64"));
    }
    super::runtime().map_err(|error| RuntimeError::new(error.to_string()))
}

impl Arguments {
    /// Marshals script values into a call's arguments. `O` is the frontend's
    /// object type; a native value that is neither an `O` nor a decimal is
    /// an error. Text becomes a managed string, made now.
    pub(crate) fn marshal<'v, O: ObjectValue>(
        values: impl IntoIterator<Item = &'v Value>,
    ) -> Result<Self, RuntimeError> {
        let mut arguments = Vec::new();
        for (index, value) in values.into_iter().enumerate() {
            arguments.push(match value {
                // A script integer is at most 64 bits wide, so this keeps them all.
                Value::Int(integer) => Argument::Integer(integer.to_i128() as u64),
                Value::Bool(flag) => Argument::Integer(u64::from(*flag)),
                Value::Float(float) => Argument::Integer(float.as_f64() as u64),
                Value::Unit => Argument::Integer(0),
                Value::Native(native) => {
                    #[cfg(feature = "xur-decimal")]
                    if let Some(halves) = native
                        .with(|decimal: &xur_std::decimal::XurDecimal| decimal.to_dotnet_regs())
                    {
                        arguments.extend(halves.into_iter().map(Argument::Integer));
                        continue;
                    }
                    let object = native
                        .with(|object: &O| object.handle().cloned())
                        .ok_or_else(|| {
                            RuntimeError::new(
                                "call arg: a native value that is not a managed object",
                            )
                        })?;
                    match object {
                        Some(object) => Argument::Object(object),
                        None if index == 0 => Argument::NullInstance,
                        None => Argument::Integer(0),
                    }
                }
                // The string made here is freed once the call has dropped
                // these arguments.
                Value::Str(text) => {
                    let string = super::runtime()
                        .and_then(|runtime| Ok(runtime.new_string_handle(text)?))
                        .map_err(|error| RuntimeError::new(format!("call arg: {error}")))?;
                    Argument::Object(string.into())
                }
                // No other kind of value has an integer slot.
                _ => {
                    return Err(RuntimeError::new("unsupported argument type for call"));
                }
            });
        }
        Ok(Self {
            arguments,
            method: None,
        })
    }

    /// These arguments, for a call of `method` (`None` for a call of an
    /// address alone).
    pub(crate) fn of_method(self, method: Option<&'static ManagedMethod>) -> Self {
        Self { method, ..self }
    }

    /// Calls the method at `address` with these arguments and then
    /// `last_float`, reading its result as `result_kind`.
    ///
    /// # Safety
    /// The script vouches that `address` is a native-callable managed
    /// method taking these arguments and returning that kind of result.
    unsafe fn call(
        &self,
        address: usize,
        last_float: Option<HandleCallArgument<'static>>,
        result_kind: HandleCallResultKind,
    ) -> Result<HandleCallResult, CallError> {
        let runtime = runtime()?;
        // SAFETY: 0 is the handle for `null`, which owns nothing.
        let null = unsafe { ObjectHandle::from_raw(runtime, 0) };
        let given = self.arguments.iter().map(|argument| match argument {
            Argument::Integer(slot) => HandleCallArgument::Integer(*slot),
            Argument::Object(object) => HandleCallArgument::Handle(object),
            Argument::NullInstance => HandleCallArgument::Handle(&null),
        });
        let arguments: Vec<HandleCallArgument<'_>> = given.chain(last_float).collect();
        let target = match self.method {
            Some(name) => CallTarget::Method { name, address },
            None => CallTarget::Address(address),
        };
        #[cfg(feature = "mono")]
        if self.method.is_some()
            && let Some(value_type) = super::by_ref_result::value_type(runtime, address)
        {
            // SAFETY: the caller's contract; the method returns a `ref` to
            // a value of that type.
            return Ok(unsafe {
                super::by_ref_result::call(runtime, target, &arguments, result_kind, &value_type)
            }?);
        }
        // SAFETY: the caller's contract; each handle is of a live object.
        Ok(unsafe { runtime.call_managed(target, &arguments, result_kind) }?)
    }

    /// Calls the method at `address`, which returns an integer or nothing.
    pub(crate) fn call_integer(&self, address: usize) -> Result<u64, CallError> {
        // SAFETY: the script vouches that `address` is a native-callable
        // managed method taking these arguments.
        match unsafe { self.call(address, None, HandleCallResultKind::Integer) }? {
            HandleCallResult::Integer(value) => Ok(value),
            other => Err(unexpected(&other)),
        }
    }

    /// Calls the method at `address`, which returns an object, and roots
    /// the result (`None` for `null`).
    pub(crate) fn call_object(
        &self,
        address: usize,
    ) -> Result<Option<SharedObjectHandle>, CallError> {
        // SAFETY: as for `call_integer`, for a method returning an object
        // reference.
        match unsafe { self.call(address, None, HandleCallResultKind::Handle) }? {
            HandleCallResult::Handle(handle) => Ok(object::shared(handle)),
            other => Err(unexpected(&other)),
        }
    }

    /// Calls the method at `address`, which returns a string, and copies
    /// the result (`None` for `null`).
    pub(crate) fn call_string(&self, address: usize) -> Result<Option<String>, CallError> {
        // SAFETY: as for `call_integer`, for a method returning a string.
        match unsafe { self.call(address, None, HandleCallResultKind::String) }? {
            HandleCallResult::String(text) => Ok(text),
            other => Err(unexpected(&other)),
        }
    }

    /// Calls the method at `address`, which returns a `double`.
    pub(crate) fn call_float(&self, address: usize) -> Result<f64, CallError> {
        // SAFETY: as for `call_integer`, for a method returning a `double`.
        match unsafe { self.call(address, None, HandleCallResultKind::Float64) }? {
            HandleCallResult::Float64(value) => Ok(value),
            other => Err(unexpected(&other)),
        }
    }

    /// Calls the method at `address`, which returns nothing and takes these
    /// arguments followed by one `float`.
    pub(crate) fn call_void_f32(&self, address: usize, value: f32) -> Result<(), CallError> {
        let last_float = Some(HandleCallArgument::Float32(value));
        // SAFETY: the script vouches that `address` is a native-callable
        // method taking these arguments and then one `float`.
        unsafe { self.call(address, last_float, HandleCallResultKind::Nothing) }.map(drop)
    }

    /// As [`call_void_f32`](Self::call_void_f32), for a trailing `double`.
    pub(crate) fn call_void_f64(&self, address: usize, value: f64) -> Result<(), CallError> {
        let last_float = Some(HandleCallArgument::Float64(value));
        // SAFETY: the script vouches that `address` is a native-callable
        // method taking these arguments and then one `double`.
        unsafe { self.call(address, last_float, HandleCallResultKind::Nothing) }.map(drop)
    }
}

/// The error for a result of another kind than the call asked for.
fn unexpected(result: &HandleCallResult) -> CallError {
    CallError::Script(RuntimeError::new(format!(
        "the call returned {result:?}, not what was asked for"
    )))
}

#[cfg(test)]
mod tests {
    use super::*;

    crate::stub::managed::object::object_value! {
        /// A stand-in object type for marshalling tests.
        struct TestObject, shown as "TestObject"
    }

    /// Each argument's integer, `None` for a null instance.
    fn integers(arguments: &Arguments) -> Vec<Option<u64>> {
        let integer = |argument: &Argument| match argument {
            Argument::Integer(slot) => Some(*slot),
            Argument::NullInstance => None,
            Argument::Object(object) => panic!("{object:?}"),
        };
        arguments.arguments.iter().map(integer).collect()
    }

    #[test]
    fn an_integer_argument_keeps_its_64_bits() {
        let arguments = Arguments::marshal::<TestObject>(&[
            Value::int(-1),
            Value::Int(u64::MAX.into()),
            Value::Bool(true),
            Value::Unit,
        ])
        .unwrap();
        assert_eq!(
            integers(&arguments),
            [Some(u64::MAX), Some(u64::MAX), Some(1), Some(0)]
        );
    }

    #[test]
    fn a_value_with_no_integer_slot_is_an_error() {
        let error = Arguments::marshal::<TestObject>(&[Value::bytes(vec![1, 2])])
            .err()
            .expect("bytes are not an argument");
        assert!(error.message().contains("unsupported argument type"));
    }

    #[cfg(all(feature = "hao-runtime", feature = "mono"))]
    #[test]
    fn a_native_value_of_another_type_is_an_error_not_a_null_argument() {
        use crate::stub::coreclr::ManagedObject;
        use crate::stub::managed::object;
        use crate::stub::mono::MonoObject;
        use crate::stub::native_hook::test_scripts::load;
        use xur_runtime::convert::into_value;

        // Using the modules registers their types, so the objects below are
        // native values of their own types.
        let vm = load(
            "use std::stub::coreclr;\nuse std::stub::mono;\nfn main() { let _ = (coreclr::null(), mono::null()); }",
        );
        let handle = vm.shared_handle();
        let null = into_value(&handle, object::null::<MonoObject>()).unwrap();

        // Its own frontend takes a null object first as a null instance, and
        // one further on as a null reference.
        let arguments =
            Arguments::marshal::<MonoObject>(&[null.clone(), Value::int(7), null.clone()]).unwrap();
        assert_eq!(integers(&arguments), [None, Some(7), Some(0)]);
        // The other frontend's call refuses it.
        let error = Arguments::marshal::<ManagedObject>(std::slice::from_ref(&null))
            .err()
            .expect("another frontend's object is not an argument");
        assert!(
            error.message().contains("not a managed object"),
            "{}",
            error.message()
        );
    }
}
