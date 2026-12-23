//! Calls of a managed method by its entry point, with a script's arguments.
//!
//! An argument is an integer or an object. Script text is passed as a
//! managed string made for the call (see [`string`](super::string)), an
//! object like any other from then on. A script object is a GC handle, not
//! an address, and it is turned into the object inside the runtime:
//!
//! - a call with no object is made with its integers as they are;
//! - a call whose only object is its first argument (the instance, for an
//!   instance method) reads the object out of its handle in the runtime's
//!   fixed helpers;
//! - any other call (an object further on, or a float taken or returned
//!   beside an object) goes through the runtime's call with handles, which
//!   reads every object out of its handle inside managed code.
//!
//! The call with handles is not always there: Mono's takes no float and at
//! most six arguments, and on CoreCLR a hook's thread can only make a call
//! of a shape (the kinds of its arguments and of its result) that was made
//! or prepared off such a thread before. Then, and only then, each object
//! is passed by its address while the runtime holds it in place
//! ([`Arguments::call_by_address`]).
//!
//! A result that is an object comes back rooted in a handle, and a string
//! as a copy, both made before the thread leaves managed code.

use std::sync::Arc;

use hao_runtime::{
    Backend, HandleCallArgument, HandleCallArgumentKind, HandleCallResult, HandleCallResultKind,
    ObjectHandle, Runtime,
};
use xur_runtime::{RuntimeError, Value};

use super::object::ObjectValue;
use super::rooted::Rooted;
use super::{RUNTIME, release};
use crate::stub::native_hook::metadata::ManagedMethod;

/// One argument of a call, marshalled from a script value.
enum Argument {
    /// An integer, a boolean, half of a decimal or a null reference: one
    /// 64-bit slot.
    Integer(u64),
    /// An object, read out of its handle when the call is made.
    Object(Arc<Rooted>),
}

/// A call's arguments, marshalled from script values, in order.
#[derive(Default)]
pub(crate) struct Arguments {
    arguments: Vec<Argument>,
    /// The method the call is of, when it is to be made through the
    /// runtime's invoke where the runtime has one that catches what the
    /// method throws (see [`invoke_route`](super::invoke_route)).
    #[cfg_attr(not(feature = "mono"), allow(dead_code))]
    invoked: Option<&'static ManagedMethod>,
    /// Whether the first argument is an object or a null one: the call's
    /// instance, which the fixed helpers read out of a handle.
    receiver_first: bool,
}

/// The float a call passes after its other arguments.
#[derive(Clone, Copy)]
enum TrailingFloat {
    None,
    Float32(f32),
    Float64(f64),
}

/// Why a call failed.
pub(crate) enum CallError {
    /// The runtime's word: what the method threw, or why the call could
    /// not be made.
    Runtime(hao_runtime::Error),
    /// The script's arguments are not a call's, or no runtime is attached.
    Script(RuntimeError),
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

fn call_error(error: hao_runtime::Error) -> CallError {
    CallError::Runtime(error)
}

/// Whether a call of `method` is made through the runtime's invoke, which
/// catches what the method throws.
#[cfg(feature = "mono")]
pub(crate) fn is_invoked(runtime: &Runtime, method: &'static ManagedMethod) -> bool {
    super::invoke_route::has_plan(runtime, method)
}

fn runtime() -> Result<&'static Runtime, RuntimeError> {
    if !cfg!(target_arch = "x86_64") {
        return Err(RuntimeError::new("calls are only supported on x86_64"));
    }
    RUNTIME
        .get()
        .ok_or_else(|| RuntimeError::new("managed runtime not initialized"))
}

/// Whether the failure is of the call with handles itself, reported before
/// the method was called: a kind or a number of arguments the runtime's
/// call doesn't take.
fn not_a_call_with_handles(error: &hao_runtime::Error) -> bool {
    matches!(
        error,
        hao_runtime::Error::UnsupportedOnBackend { .. }
            | hao_runtime::Error::TooManyArguments { .. }
    )
}

impl Arguments {
    /// Marshals script values into a call's arguments. `O` is the frontend's
    /// object type; a native value that is neither an `O` nor a decimal is
    /// an error. Text becomes a managed string, made now.
    pub(crate) fn marshal<'v, O: ObjectValue>(
        values: impl IntoIterator<Item = &'v Value>,
    ) -> Result<Self, RuntimeError> {
        let mut arguments = Self::default();
        for (index, value) in values.into_iter().enumerate() {
            match value {
                // A script integer is at most 64 bits wide, so this keeps them all.
                Value::Int(integer) => arguments.push_integer(integer.to_i128() as u64),
                Value::Bool(flag) => arguments.push_integer(u64::from(*flag)),
                Value::Float(float) => arguments.push_integer(float.as_f64() as u64),
                Value::Unit => arguments.push_integer(0),
                Value::Native(native) => {
                    #[cfg(feature = "xur-decimal")]
                    if let Some(halves) = native
                        .with(|decimal: &xur_std::decimal::XurDecimal| decimal.to_dotnet_regs())
                    {
                        halves
                            .into_iter()
                            .for_each(|half| arguments.push_integer(half));
                        continue;
                    }
                    let object = native
                        .with(|object: &O| object.rooted().cloned())
                        .ok_or_else(|| {
                            RuntimeError::new(
                                "call arg: a native value that is not a managed object",
                            )
                        })?;
                    arguments.push_object(index, object);
                }
                // The string made here is freed once the call has dropped
                // these arguments.
                Value::Str(text) => {
                    let string = super::string::rooted_string(text)
                        .map_err(|error| RuntimeError::new(format!("call arg: {error}")))?;
                    arguments.push_object(index, Some(string));
                }
                // No other kind of value has an integer slot.
                _ => {
                    return Err(RuntimeError::new("unsupported argument type for call"));
                }
            }
        }
        Ok(arguments)
    }

    /// These arguments, for a call of `method` (`None` for a call of an
    /// address alone, which jumps to it).
    pub(crate) fn of_method(mut self, method: Option<&'static ManagedMethod>) -> Self {
        self.invoked = method;
        self
    }

    /// Makes the call through the runtime's invoke, if it is of a method
    /// the runtime invokes: `None` when the call is to be made by jumping to
    /// the method's code.
    ///
    /// # Safety
    /// As for [`call`](Self::call).
    #[cfg(feature = "mono")]
    unsafe fn call_through_invoke(
        &self,
        runtime: &Runtime,
        trailing: TrailingFloat,
        result_kind: HandleCallResultKind,
    ) -> Option<Result<HandleCallResult, CallError>> {
        use super::invoke_route::{self, LastFloat, Slot};
        let method = self.invoked?;
        if runtime.backend() != Backend::Mono {
            return None;
        }
        runtime.attach_thread();
        // The addresses stay in locals of this thread, which the runtime
        // has attached, from here to the call: the collector neither moves
        // nor frees what they name.
        let slots: Result<Vec<Slot>, RuntimeError> = self
            .arguments
            .iter()
            .map(|argument| match argument {
                Argument::Integer(slot) => Ok(Slot::Integer(*slot)),
                Argument::Object(rooted) => rooted
                    .address()
                    .map(Slot::Object)
                    .map_err(|error| RuntimeError::new(format!("call arg: {error}"))),
            })
            .collect();
        let slots = match slots {
            Ok(slots) => slots,
            Err(error) => return Some(Err(error.into())),
        };
        let last = match trailing {
            TrailingFloat::None => LastFloat::None,
            TrailingFloat::Float32(value) => LastFloat::Float32(value),
            TrailingFloat::Float64(value) => LastFloat::Float64(value),
        };
        // SAFETY: the caller's contract; the object slots were read just
        // above on this attached thread.
        unsafe { invoke_route::call(runtime, method, &slots, last, result_kind) }
            .map(|result| result.map_err(call_error))
    }

    fn push_integer(&mut self, slot: u64) {
        self.arguments.push(Argument::Integer(slot));
    }

    /// Adds the object argument at `index` of the script's values (`None`
    /// for a null object).
    fn push_object(&mut self, index: usize, object: Option<Arc<Rooted>>) {
        self.receiver_first |= index == 0;
        self.arguments.push(match object {
            Some(rooted) => Argument::Object(rooted),
            None => Argument::Integer(0),
        });
    }

    /// Whether any argument after the first is an object.
    fn has_an_object_after_the_first(&self) -> bool {
        let later = self.arguments.iter().skip(1);
        later
            .into_iter()
            .any(|argument| matches!(argument, Argument::Object(_)))
    }

    /// Whether any argument is an object.
    fn has_an_object(&self) -> bool {
        matches!(self.arguments.first(), Some(Argument::Object(_)))
            || self.has_an_object_after_the_first()
    }

    /// Every argument's slot, an object's left 0 for whoever passes the
    /// object to fill.
    fn integer_slots(&self) -> Vec<u64> {
        self.arguments
            .iter()
            .map(|argument| match argument {
                Argument::Integer(slot) => *slot,
                Argument::Object(_) => 0,
            })
            .collect()
    }

    /// The slots of the arguments after the first, none of which is an
    /// object.
    fn integers_after_the_first(&self) -> Vec<u64> {
        let later = self.arguments.iter().skip(1);
        later
            .map(|argument| match argument {
                Argument::Integer(slot) => *slot,
                // Not reached: the caller has seen there is no such object.
                Argument::Object(_) => 0,
            })
            .collect()
    }

    /// Calls the method at `pointer` with these arguments and then
    /// `trailing`, reading its result as `result_kind`, by the route the
    /// arguments need (see the module docs).
    ///
    /// # Safety
    /// The script vouches that `pointer` is a native-callable managed
    /// method taking these arguments and returning that kind of result.
    unsafe fn call(
        &self,
        pointer: usize,
        trailing: TrailingFloat,
        result_kind: HandleCallResultKind,
    ) -> Result<HandleCallResult, CallError> {
        let runtime = runtime()?;
        release::free_pending_here();
        #[cfg(feature = "mono")]
        // SAFETY: the caller's contract.
        if let Some(result) = unsafe { self.call_through_invoke(runtime, trailing, result_kind) } {
            return result;
        }
        if !self.has_an_object() && !self.receiver_first {
            // SAFETY: the caller's contract; the slots are the arguments.
            return unsafe {
                Self::call_with_slots(
                    runtime,
                    pointer,
                    &self.integer_slots(),
                    trailing,
                    result_kind,
                )
            };
        }
        let fixed_helper_takes_it = self.receiver_first
            && !self.has_an_object_after_the_first()
            && matches!(trailing, TrailingFloat::None)
            && matches!(
                result_kind,
                HandleCallResultKind::Integer
                    | HandleCallResultKind::Handle
                    | HandleCallResultKind::String
            );
        // SAFETY: 0 is the handle for `null`, which owns nothing.
        let null = unsafe { ObjectHandle::from_raw(runtime, 0) };
        if fixed_helper_takes_it {
            let receiver = match self.arguments.first() {
                Some(Argument::Object(rooted)) => rooted.handle(),
                Some(Argument::Integer(_)) | None => &null,
            };
            let rest = self.integers_after_the_first();
            // SAFETY (each): the caller's contract, for a method taking the
            // handle's object first.
            return match result_kind {
                HandleCallResultKind::Integer => {
                    unsafe { runtime.call_on_handle(pointer, receiver, &rest) }
                        .map(HandleCallResult::Integer)
                }
                HandleCallResultKind::Handle => {
                    unsafe { runtime.call_on_handle_returning_handle(pointer, receiver, &rest) }
                        .map(HandleCallResult::Handle)
                }
                HandleCallResultKind::String => {
                    unsafe { runtime.call_on_handle_returning_string(pointer, receiver, &rest) }
                        .map(HandleCallResult::String)
                }
                // Not reached: `fixed_helper_takes_it` names the kinds above.
                HandleCallResultKind::Nothing
                | HandleCallResultKind::Float32
                | HandleCallResultKind::Float64 => Err(hao_runtime::Error::Other(
                    "no fixed helper returns this kind of result".to_owned(),
                )),
            }
            .map_err(call_error);
        }

        let mut with_handles: Vec<HandleCallArgument<'_>> = self
            .arguments
            .iter()
            .map(|argument| match argument {
                Argument::Integer(slot) => HandleCallArgument::Integer(*slot),
                Argument::Object(rooted) => HandleCallArgument::Handle(rooted.handle()),
            })
            .collect();
        match trailing {
            TrailingFloat::None => {}
            TrailingFloat::Float32(value) => with_handles.push(HandleCallArgument::Float32(value)),
            TrailingFloat::Float64(value) => with_handles.push(HandleCallArgument::Float64(value)),
        }
        if Self::can_call_with_handles_here(runtime, &with_handles, result_kind) {
            // SAFETY: the caller's contract; each handle is of a live object.
            match unsafe { runtime.call_with_handles(pointer, &with_handles, result_kind) } {
                Err(error) if not_a_call_with_handles(&error) => {}
                result => return result.map_err(call_error),
            }
        }
        // SAFETY: the caller's contract.
        unsafe { self.call_by_address(runtime, pointer, trailing, result_kind) }
    }

    /// Whether the calling thread can make a call with handles of this
    /// shape now. Only a CoreCLR thread in cooperative mode (a hook's) can
    /// fail to: it can't generate the helper for a shape no call has been
    /// made with or prepared for.
    fn can_call_with_handles_here(
        runtime: &Runtime,
        arguments: &[HandleCallArgument<'_>],
        result_kind: HandleCallResultKind,
    ) -> bool {
        if runtime.backend() != Backend::CoreClr || !hao_runtime::gc_mode::is_cooperative() {
            return true;
        }
        let kinds: Vec<HandleCallArgumentKind> =
            arguments.iter().map(HandleCallArgument::kind).collect();
        // On such a thread this only looks the shape up.
        runtime.warm_handle_call(&kinds, result_kind).is_ok()
    }

    /// Calls with each object passed by its address while the runtime
    /// holds the object in place: the route for a call the runtime's call
    /// with handles doesn't take.
    ///
    /// # Safety
    /// As for [`call`](Self::call).
    unsafe fn call_by_address(
        &self,
        runtime: &Runtime,
        pointer: usize,
        trailing: TrailingFloat,
        result_kind: HandleCallResultKind,
    ) -> Result<HandleCallResult, CallError> {
        let mut slots = self.integer_slots();
        self.with_objects_held_from(0, &mut slots, &mut |slots| {
            // SAFETY: the caller's contract; an object's slot holds its
            // address, which is the object's until this returns.
            unsafe { Self::call_with_slots(runtime, pointer, slots, trailing, result_kind) }
        })
    }

    /// Runs `call` with `slots` once every object argument from `index` on
    /// is held in place and its slot holds its address.
    fn with_objects_held_from(
        &self,
        index: usize,
        slots: &mut Vec<u64>,
        call: &mut dyn FnMut(&[u64]) -> Result<HandleCallResult, CallError>,
    ) -> Result<HandleCallResult, CallError> {
        let next_object =
            self.arguments
                .iter()
                .enumerate()
                .skip(index)
                .find_map(|(position, argument)| match argument {
                    Argument::Object(rooted) => Some((position, rooted)),
                    Argument::Integer(_) => None,
                });
        let Some((position, rooted)) = next_object else {
            return call(slots);
        };
        rooted
            .handle()
            .with_pinned_address(|address| {
                hao_runtime::memory::check_readable(address, 8)
                    .map_err(|error| RuntimeError::new(format!("call arg: {error}")))?;
                slots[position] = address as u64;
                self.with_objects_held_from(position + 1, slots, call)
            })
            .map_err(call_error)?
    }

    /// Calls the method at `pointer` with integer `slots` and then
    /// `trailing`.
    ///
    /// # Safety
    /// As for [`call`](Self::call), each slot being what the method takes
    /// there.
    unsafe fn call_with_slots(
        runtime: &Runtime,
        pointer: usize,
        slots: &[u64],
        trailing: TrailingFloat,
        result_kind: HandleCallResultKind,
    ) -> Result<HandleCallResult, CallError> {
        // SAFETY (each): the caller's contract.
        match (trailing, result_kind) {
            (TrailingFloat::None, HandleCallResultKind::Integer) => {
                unsafe { runtime.try_call_integers(pointer, slots) }.map(HandleCallResult::Integer)
            }
            (TrailingFloat::None, HandleCallResultKind::Handle) => {
                unsafe { runtime.call_returning_handle(pointer, slots) }
                    .map(HandleCallResult::Handle)
            }
            (TrailingFloat::None, HandleCallResultKind::String) => {
                unsafe { runtime.call_returning_string(pointer, slots) }
                    .map(HandleCallResult::String)
            }
            (TrailingFloat::None, HandleCallResultKind::Float64) => {
                unsafe { runtime.try_call_f64(pointer, slots) }.map(HandleCallResult::Float64)
            }
            (TrailingFloat::Float32(value), HandleCallResultKind::Nothing) => {
                unsafe { runtime.try_call_void_f32(pointer, slots, value) }
                    .map(|()| HandleCallResult::Nothing)
            }
            (TrailingFloat::Float64(value), HandleCallResultKind::Nothing) => {
                unsafe { runtime.try_call_void_f64(pointer, slots, value) }
                    .map(|()| HandleCallResult::Nothing)
            }
            // No script call is of these shapes.
            (
                TrailingFloat::None,
                HandleCallResultKind::Nothing | HandleCallResultKind::Float32,
            )
            | (
                TrailingFloat::Float32(_) | TrailingFloat::Float64(_),
                HandleCallResultKind::Integer
                | HandleCallResultKind::Handle
                | HandleCallResultKind::String
                | HandleCallResultKind::Float32
                | HandleCallResultKind::Float64,
            ) => Err(hao_runtime::Error::Other(
                "no call takes these arguments and returns this kind of result".to_owned(),
            )),
        }
        .map_err(call_error)
    }

    /// Calls the method at `pointer`, which returns an integer or nothing.
    pub(crate) fn call_integer(&self, pointer: usize) -> Result<u64, CallError> {
        // SAFETY: the script vouches that `pointer` is a native-callable
        // managed method taking these arguments.
        match unsafe { self.call(pointer, TrailingFloat::None, HandleCallResultKind::Integer) }? {
            HandleCallResult::Integer(value) => Ok(value),
            other => Err(unexpected(&other).into()),
        }
    }

    /// Calls the method at `pointer`, which returns an object, and roots
    /// the result (`None` for `null`).
    pub(crate) fn call_object(&self, pointer: usize) -> Result<Option<Arc<Rooted>>, CallError> {
        // SAFETY: as for `call_integer`, for a method returning an object
        // reference.
        match unsafe { self.call(pointer, TrailingFloat::None, HandleCallResultKind::Handle) }? {
            HandleCallResult::Handle(handle) => Ok(Rooted::from_handle(handle)),
            other => Err(unexpected(&other).into()),
        }
    }

    /// Calls the method at `pointer`, which returns a string, and copies
    /// the result (`None` for `null`).
    pub(crate) fn call_string(&self, pointer: usize) -> Result<Option<String>, CallError> {
        // SAFETY: as for `call_integer`, for a method returning a string.
        match unsafe { self.call(pointer, TrailingFloat::None, HandleCallResultKind::String) }? {
            HandleCallResult::String(text) => Ok(text),
            other => Err(unexpected(&other).into()),
        }
    }

    /// Calls the method at `pointer`, which returns a `double`.
    pub(crate) fn call_float(&self, pointer: usize) -> Result<f64, CallError> {
        // SAFETY: as for `call_integer`, for a method returning a `double`.
        match unsafe { self.call(pointer, TrailingFloat::None, HandleCallResultKind::Float64) }? {
            HandleCallResult::Float64(value) => Ok(value),
            other => Err(unexpected(&other).into()),
        }
    }

    /// Calls the method at `pointer`, which returns nothing and takes these
    /// arguments followed by one `float`.
    pub(crate) fn call_void_f32(&self, pointer: usize, value: f32) -> Result<(), CallError> {
        // SAFETY: the script vouches that `pointer` is a native-callable
        // method taking these arguments and then one `f32`.
        let trailing = TrailingFloat::Float32(value);
        unsafe { self.call(pointer, trailing, HandleCallResultKind::Nothing) }.map(drop)
    }

    /// As [`call_void_f32`](Self::call_void_f32), for a trailing `double`.
    pub(crate) fn call_void_f64(&self, pointer: usize, value: f64) -> Result<(), CallError> {
        // SAFETY: the script vouches that `pointer` is a native-callable
        // method taking these arguments and then one `f64`.
        let trailing = TrailingFloat::Float64(value);
        unsafe { self.call(pointer, trailing, HandleCallResultKind::Nothing) }.map(drop)
    }
}

/// The error for a result of another kind than the call asked for.
fn unexpected(result: &HandleCallResult) -> RuntimeError {
    RuntimeError::new(format!(
        "the call returned {result:?}, not what was asked for"
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    crate::stub::managed::object::object_value! {
        /// A stand-in object type for marshalling tests.
        struct TestObject, shown as "TestObject"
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
        assert!(!arguments.receiver_first);
        assert!(!arguments.has_an_object());
        assert_eq!(arguments.integer_slots(), [u64::MAX, u64::MAX, 1, 0]);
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

        // Its own frontend takes a null object first as a null receiver, and
        // one further on as a null reference.
        let arguments =
            Arguments::marshal::<MonoObject>(&[null.clone(), Value::int(7), null.clone()]).unwrap();
        assert!(arguments.receiver_first);
        assert!(!arguments.has_an_object());
        assert_eq!(arguments.integers_after_the_first(), [7, 0]);
        assert_eq!(arguments.integer_slots(), [0, 7, 0]);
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
