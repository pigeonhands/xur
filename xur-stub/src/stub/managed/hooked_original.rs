//! A hook's call of the managed method it is on, made from inside its
//! callback so that what the method throws is caught.
//!
//! A callback that calls the original has the hook's native frames between
//! the method and its caller, and neither runtime takes an exception across
//! them. So the call is made through a helper of the runtime's that catches,
//! which is itself beneath the hook's frames and stops the exception before
//! it reaches them. The exception is kept as an object: once the hook is off
//! the stack it is [thrown again](crate::stub::native_hook::rethrow) into
//! the method's caller, unless the callback answered for the method. The
//! method itself has run once.
//!
//! How the call is made is settled when the hook is installed, where the
//! helper can be compiled (a hook's own thread can't on CoreCLR), and a
//! method no helper can call is [refused](Route::Refused) there: the
//! callback's call of the original is then an error before anything runs.
//!
//! - [`Route::Caught`] passes up to 16 integers, floats and objects, in any
//!   order, to the hook's way back to the method's code.
//! - [`Route::Invoked`] is Mono's own invoke of the method, for one that
//!   takes or returns a struct by value or takes more arguments. It needs
//!   the method's name, and it enters the hooked code again: the hook lets
//!   that one entry [through](pass_through) to the method.

use std::sync::Arc;

use hao_runtime::{
    Backend, CaughtException, HandleCallArgument, HandleCallArgumentKind, HandleCallOutcome,
    HandleCallResult, HandleCallResultKind, MAX_HANDLE_CALL_ARGUMENTS, ObjectHandle, Runtime,
};
use hooking::native::{Type, Value};
use xur_runtime::Value as XurValue;
use xur_runtime::convert::{ConvertCx, into_value};

use super::object::ObjectValue;
use super::rooted::Rooted;
use crate::stub::native_hook::declared::{Conversion, Param, int_native, int_value};
use crate::stub::native_hook::metadata::ManagedMethod;
use crate::stub::native_hook::{rethrow, value_types};

#[cfg(feature = "mono")]
mod invoked;
#[cfg(feature = "mono")]
pub(crate) use invoked::pass_through;

/// One hook, among those on its method.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct HookId {
    /// Where the hook is: the start of the method's code.
    pub(crate) address: usize,
    /// Any value that no other hook at the address has.
    pub(crate) own: usize,
}

/// How the original of one hook is called from its callback.
pub(crate) enum Route {
    /// Through the runtime's catching helper.
    Caught(HandleCall),
    /// Through the runtime's invoke of the method.
    #[cfg(feature = "mono")]
    Invoked(invoked::Invocation),
    /// It can't be, for this reason.
    Refused(String),
}

/// How an original ended.
pub(crate) enum Ended {
    Returned(Returned),
    /// What it threw, caught.
    Threw(CaughtException),
}

/// What an original returned.
pub(crate) enum Returned {
    /// A value of the hook's declared return type.
    Native(Value),
    /// The frontend's object, as a script value.
    Object(XurValue),
}

/// How one argument is passed to the catching helper.
#[derive(Clone, Copy)]
enum Passed {
    Integer,
    Float32,
    Float64,
    Object,
    /// A 16-byte struct of integers, as the two integers the convention
    /// passes it as.
    TwoIntegers,
    /// A struct, as the address of a copy of it: how the convention passes
    /// any that is larger than a register.
    CopyAddress,
}

impl Passed {
    fn kinds(self) -> &'static [HandleCallArgumentKind] {
        use HandleCallArgumentKind::{Float32, Float64, Handle, Integer};
        match self {
            Passed::Integer | Passed::CopyAddress => &[Integer],
            Passed::Float32 => &[Float32],
            Passed::Float64 => &[Float64],
            Passed::Object => &[Handle],
            Passed::TwoIntegers => &[Integer, Integer],
        }
    }
}

/// A prepared call through the runtime's catching helper.
pub(crate) struct HandleCall {
    passed: Vec<Passed>,
    result: HandleCallResultKind,
}

/// The integer registers of the System V convention, which a struct is
/// passed in whole or not at all.
const INTEGER_REGISTERS: usize = 6;

/// How a hook on a function taking `params` and returning `ret` calls its
/// original. `method` is the method, if it was found by name.
pub(crate) fn route(
    method: Option<&'static ManagedMethod>,
    params: &[Param],
    ret: &Param,
) -> Route {
    let Some(runtime) = super::RUNTIME.get() else {
        return Route::Refused("no managed runtime is attached".to_owned());
    };
    let why = match HandleCall::new(params, ret) {
        Ok(call) => {
            return match prepared(runtime, &call) {
                Ok(()) => Route::Caught(call),
                Err(error) => Route::Refused(format!(
                    "the runtime could not be prepared for the call: {error}"
                )),
            };
        }
        Err(why) => why,
    };
    match runtime.backend() {
        Backend::CoreClr => Route::Refused(why),
        #[cfg(feature = "mono")]
        Backend::Mono => {
            let invocation = match method {
                Some(method) => invoked::Invocation::new(runtime, method, params, ret),
                None => Err("the hooked method was not found by name".to_owned()),
            };
            let prepared = invocation.and_then(|invocation| {
                rethrow::prepare(runtime).map_err(|error| error.to_string())?;
                Ok(invocation)
            });
            match prepared {
                Ok(invocation) => Route::Invoked(invocation),
                Err(also) => Route::Refused(format!("{why}, and {also}")),
            }
        }
        #[cfg(not(feature = "mono"))]
        Backend::Mono => {
            let _ = method;
            Route::Refused(why)
        }
    }
}

/// Compiles what `call` goes through, and what throws its exception again.
fn prepared(runtime: &Runtime, call: &HandleCall) -> Result<(), hao_runtime::Error> {
    let kinds: Vec<HandleCallArgumentKind> = call
        .passed
        .iter()
        .flat_map(|passed| passed.kinds())
        .copied()
        .collect();
    let prepare = || {
        super::warm_try_call().map_err(|error| hao_runtime::Error::Other(error.to_string()))?;
        runtime.warm_handle_call(&kinds, call.result)?;
        rethrow::prepare(runtime)
    };
    // A hook installed from another hook's callback: the thread has to be
    // out of managed code while the runtime compiles.
    if hao_runtime::gc_mode::is_cooperative() {
        runtime.in_gc_safe_region(prepare)?
    } else {
        prepare()
    }
}

impl HandleCall {
    /// The call for a function of these types, or why the helper can't make
    /// it.
    fn new(params: &[Param], ret: &Param) -> Result<Self, String> {
        let mut passed = Vec::with_capacity(params.len());
        let mut integers = 0;
        for (index, param) in params.iter().enumerate() {
            let by_value = || format!("parameter {index} is a struct passed by value");
            let how = match param.conversion {
                Conversion::Int | Conversion::Bool | Conversion::Pointer => Passed::Integer,
                Conversion::Float if param.native == Type::F32 => Passed::Float32,
                Conversion::Float => Passed::Float64,
                Conversion::Value(value_type) if value_type.passed_by.is_some() => Passed::Object,
                Conversion::Value(value_type) if value_types::is_decimal(value_type) => {
                    if cfg!(windows) {
                        Passed::CopyAddress
                    } else if integers + 1 == INTEGER_REGISTERS {
                        // The struct goes on the stack and a later integer
                        // in the register, which two integers would not.
                        return Err(format!("{}, past the registers", by_value()));
                    } else {
                        Passed::TwoIntegers
                    }
                }
                Conversion::Value(_) | Conversion::Opaque => return Err(by_value()),
                #[cfg(feature = "il2cpp-runtime")]
                Conversion::Bytes => return Err(by_value()),
                Conversion::Unit => return Err(format!("parameter {index} is nothing")),
            };
            integers += match how {
                Passed::Integer | Passed::Object | Passed::CopyAddress => 1,
                Passed::TwoIntegers => 2,
                Passed::Float32 | Passed::Float64 => 0,
            };
            passed.push(how);
        }
        let slots: usize = passed.iter().map(|passed| passed.kinds().len()).sum();
        if slots > MAX_HANDLE_CALL_ARGUMENTS {
            return Err(format!(
                "it takes {} arguments, more than the {MAX_HANDLE_CALL_ARGUMENTS} such a call passes",
                params.len()
            ));
        }
        let result = match ret.conversion {
            Conversion::Unit => HandleCallResultKind::Nothing,
            Conversion::Int | Conversion::Bool | Conversion::Pointer => {
                HandleCallResultKind::Integer
            }
            Conversion::Float if ret.native == Type::F32 => HandleCallResultKind::Float32,
            Conversion::Float => HandleCallResultKind::Float64,
            Conversion::Value(value_type) if value_type.passed_by.is_some() => {
                HandleCallResultKind::Handle
            }
            Conversion::Value(_) | Conversion::Opaque => {
                return Err("it returns a struct by value".to_owned());
            }
            #[cfg(feature = "il2cpp-runtime")]
            Conversion::Bytes => return Err("it returns a struct by value".to_owned()),
        };
        Ok(Self { passed, result })
    }

    /// Calls the method's code at `code` with `natives`, the script's
    /// `values` as the hook's types, and reads the result as `ret`.
    fn call(
        &self,
        cx: &dyn ConvertCx,
        code: usize,
        values: &[XurValue],
        natives: &[Value],
        ret: &Param,
    ) -> Result<Ended, String> {
        let runtime = super::RUNTIME
            .get()
            .ok_or("no managed runtime is attached")?;
        // SAFETY: 0 is the handle for `null`, which owns nothing.
        let null = unsafe { ObjectHandle::from_raw(runtime, 0) };
        // What the arguments below refer to, kept until the call is over.
        let objects: Vec<Option<Arc<Rooted>>> = values.iter().map(rooted).collect();
        let copies: Vec<[u64; 2]> = natives.iter().map(two_integers).collect();
        let mut arguments = Vec::with_capacity(MAX_HANDLE_CALL_ARGUMENTS);
        for (index, (passed, native)) in self.passed.iter().zip(natives).enumerate() {
            match (passed, native) {
                (Passed::Float32, Value::F32(value)) => {
                    arguments.push(HandleCallArgument::Float32(*value));
                }
                (Passed::Float64, Value::F64(value)) => {
                    arguments.push(HandleCallArgument::Float64(*value));
                }
                (Passed::Object, _) => arguments.push(HandleCallArgument::Handle(
                    objects[index]
                        .as_ref()
                        .map_or(&null, |rooted| rooted.handle()),
                )),
                (Passed::TwoIntegers, _) => arguments.extend(
                    copies[index]
                        .iter()
                        .map(|half| HandleCallArgument::Integer(*half)),
                ),
                (Passed::CopyAddress, _) => arguments.push(HandleCallArgument::Integer(
                    copies[index].as_ptr() as usize as u64,
                )),
                (Passed::Integer | Passed::Float32 | Passed::Float64, native) => {
                    let integer = int_value(native)
                        .ok_or_else(|| format!("argument {index} is not of its type"))?;
                    arguments.push(HandleCallArgument::Integer(integer.to_i128() as u64));
                }
            }
        }
        // SAFETY: `code` is the hook's way to the method's own code, and the
        // arguments and the result are of the types the hook has of it.
        let outcome =
            unsafe { runtime.call_with_handles_keeping_exception(code, &arguments, self.result) }
                .map_err(|error| error.to_string())?;
        let returned = match outcome {
            HandleCallOutcome::Threw(caught) => return Ok(Ended::Threw(caught)),
            HandleCallOutcome::Returned(returned) => returned,
        };
        Ok(Ended::Returned(match returned {
            HandleCallResult::Nothing | HandleCallResult::String(_) => {
                Returned::Native(Value::Void)
            }
            HandleCallResult::Integer(bits) => Returned::Native(
                int_native(&ret.native, i128::from(bits)).ok_or("the result is not an integer")?,
            ),
            HandleCallResult::Float32(value) => Returned::Native(Value::F32(value)),
            HandleCallResult::Float64(value) => Returned::Native(Value::F64(value)),
            HandleCallResult::Handle(handle) => {
                Returned::Object(object(cx, runtime, Rooted::from_handle(handle))?)
            }
        }))
    }
}

impl Route {
    /// Calls the original of `hook` with the script's `values`, which are `natives` as the hook's
    /// types. `code` is the hook's way to the method's own code, and `ret`
    /// what the hook has the method return. An error is one of making the
    /// call: the method has not run.
    pub(crate) fn call(
        &self,
        cx: &dyn ConvertCx,
        hook: HookId,
        code: usize,
        values: &[XurValue],
        natives: &[Value],
        ret: &Param,
    ) -> Result<Ended, String> {
        super::release::free_pending_here();
        match self {
            Route::Caught(call) => call.call(cx, code, values, natives, ret),
            #[cfg(feature = "mono")]
            Route::Invoked(invocation) => invocation.call(cx, hook, values, natives, ret),
            Route::Refused(why) => {
                let _ = hook;
                Err(format!("this hook can't call its original: {why}"))
            }
        }
    }
}

/// The handle of a frontend's object value: `None` for a null object, and
/// for a value that is none.
fn rooted(value: &XurValue) -> Option<Arc<Rooted>> {
    let XurValue::Native(native) = value else {
        return None;
    };
    #[cfg(feature = "hao-runtime")]
    if let Some(rooted) =
        native.with(|object: &crate::stub::coreclr::ManagedObject| object.rooted().cloned())
    {
        return rooted;
    }
    #[cfg(feature = "mono")]
    if let Some(rooted) =
        native.with(|object: &crate::stub::mono::MonoObject| object.rooted().cloned())
    {
        return rooted;
    }
    None
}

#[cfg(not(all(feature = "hao-runtime", feature = "mono")))]
const NO_OBJECTS: &str = "this build has no objects of the attached runtime";

/// `rooted` as the object of `runtime`'s frontend.
fn object(
    cx: &dyn ConvertCx,
    runtime: &Runtime,
    rooted: Option<Arc<Rooted>>,
) -> Result<XurValue, String> {
    let value = match runtime.backend() {
        #[cfg(feature = "hao-runtime")]
        Backend::CoreClr => {
            into_value(cx, crate::stub::coreclr::ManagedObject::from_rooted(rooted))
        }
        #[cfg(feature = "mono")]
        Backend::Mono => into_value(cx, crate::stub::mono::MonoObject::from_rooted(rooted)),
        #[cfg(not(feature = "hao-runtime"))]
        Backend::CoreClr => return Err(NO_OBJECTS.to_owned()),
        #[cfg(not(feature = "mono"))]
        Backend::Mono => return Err(NO_OBJECTS.to_owned()),
    };
    value.map_err(|error| error.message().to_owned())
}

/// The 16 bytes of a struct of that size; zeros for any other value.
fn two_integers(value: &Value) -> [u64; 2] {
    let mut halves = [0u64; 2];
    if let Value::Struct(_) = value
        && crate::stub::native_hook::declared::layout_size(&value.ty()) == size_of_val(&halves)
    {
        // SAFETY: the value is as large as `halves`.
        unsafe { value.write_to(halves.as_mut_ptr().cast()) };
    }
    halves
}
