//! A hook's call of the managed method it is on, made from inside its
//! callback so that what the method throws is caught.
//!
//! A callback that calls the original has the hook's native frames between
//! the method and its caller, and neither runtime takes an exception across
//! them. hao-runtime's [`OriginalCall`] makes the call through something of
//! the runtime's that catches, beneath those frames. The exception is kept:
//! once the hook is off the stack it is thrown again into the method's
//! caller, unless the callback answered for the method. The method itself
//! has run once.
//!
//! How the call is made is settled when the hook is installed, where what it
//! goes through can be compiled, and a method that can't be called is
//! [refused](Route::Refused) there: the callback's call of the original is
//! then an error before anything runs.

use hao_runtime::{
    Backend, CaughtException, HookedType, ObjectHandle, OriginalArgument, OriginalCall,
    OriginalOutcome, OriginalResult, SharedObjectHandle,
};
use hooking::NativeOutcome;
use hooking::native::{Type, Value};
use xur_runtime::Value as XurValue;
use xur_runtime::convert::{ConvertCx, into_value};

use super::object::{ObjectValue, in_handle};
use crate::stub::native_hook::declared::{Conversion, Param};
use crate::stub::native_hook::managed_method::ManagedMethod;

/// How the original of one hook is called from its callback.
pub(crate) enum Route {
    /// Through the runtime.
    Prepared(OriginalCall),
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

/// The type the hook has for an argument or the result.
fn hooked_type(param: &Param) -> HookedType {
    match param.conversion {
        Conversion::Value(value_type) if value_type.passed_by.is_some() => HookedType::Object,
        Conversion::Unit => HookedType::Value(Type::Void),
        Conversion::Int
        | Conversion::Bool
        | Conversion::Float
        | Conversion::Pointer(_)
        | Conversion::Value(_)
        | Conversion::Opaque => HookedType::Value(param.native.clone()),
        #[cfg(feature = "il2cpp-runtime")]
        Conversion::Bytes => HookedType::Value(param.native.clone()),
    }
}

/// How a hook on a function taking `params` and returning `ret` calls its
/// original. `method` is the method, if it was found by name.
pub(crate) fn route(
    method: Option<&'static ManagedMethod>,
    params: &[Param],
    ret: &Param,
) -> Route {
    let runtime = match super::runtime() {
        Ok(runtime) => runtime,
        Err(error) => return Route::Refused(error.to_string()),
    };
    let parameters: Vec<HookedType> = params.iter().map(hooked_type).collect();
    match OriginalCall::prepare(runtime, &parameters, &hooked_type(ret), method) {
        Ok(call) => Route::Prepared(call),
        Err(error) => Route::Refused(error.to_string()),
    }
}

/// Whether this entry of a hook at `address` is a callback's call of the
/// original on its way to the method: the hook's own callback's, whose
/// `route` it is called by, or that of a hook beneath. The hook lets it
/// through, without a word to its callback.
pub(crate) fn pass_through(address: usize, route: Option<&Route>) -> bool {
    let is_its_own = match route {
        Some(Route::Prepared(call)) => call.let_through(),
        Some(Route::Refused(_)) | None => false,
    };
    is_its_own || OriginalCall::is_on_its_way_to(address)
}

impl Route {
    /// Calls the original with the script's `values`, which are `natives` as
    /// the hook's types. `code` is the hook's way to the method's own code.
    /// An error is one of making the call: the method has not run.
    pub(crate) fn call(
        &self,
        cx: &dyn ConvertCx,
        code: usize,
        values: &[XurValue],
        natives: &[Value],
        params: &[Param],
    ) -> Result<Ended, String> {
        let call = match self {
            Route::Prepared(call) => call,
            Route::Refused(why) => {
                return Err(format!("this hook can't call its original: {why}"));
            }
        };
        let runtime = super::runtime().map_err(|error| error.to_string())?;
        // SAFETY: 0 is the handle for `null`, which owns nothing.
        let null = unsafe { ObjectHandle::from_raw(runtime, 0) };
        // What the arguments below refer to, kept until the call is over.
        let objects: Vec<Option<SharedObjectHandle>> = values.iter().map(handle_of).collect();
        let arguments: Vec<OriginalArgument<'_>> = params
            .iter()
            .zip(&objects)
            .zip(natives)
            .map(|((param, object), native)| match hooked_type(param) {
                HookedType::Object => {
                    OriginalArgument::Object(object.as_ref().map_or(&null, |handle| handle))
                }
                HookedType::Value(_) => OriginalArgument::Value(native.clone()),
            })
            .collect();
        // SAFETY: `code` is the hook's way to the method's own code, and the
        // arguments are of the types the hook has of it.
        let outcome = unsafe { call.call(code, &arguments) }.map_err(|error| error.to_string())?;
        Ok(match outcome {
            OriginalOutcome::Threw(caught) => Ended::Threw(caught),
            OriginalOutcome::Returned(OriginalResult::Value(value)) => {
                Ended::Returned(Returned::Native(value))
            }
            OriginalOutcome::Returned(OriginalResult::Object(handle)) => {
                Ended::Returned(Returned::Object(object(cx, runtime.backend(), handle)?))
            }
        })
    }
}

/// What becomes of a hooked call whose original threw `caught`: its caller
/// catches that exception.
pub(crate) fn rethrown(caught: CaughtException, ret: &Param) -> NativeOutcome {
    match caught.rethrow_on_resume() {
        Ok(address) => NativeOutcome::ResumeAt(address),
        // Not reached: what this needs was compiled with the hook. The
        // method has run, so it is not to be resumed.
        Err(error) => {
            crate::log_error(format_args!(
                "hook: the original's exception can't be thrown on, and its caller gets a \
                 default value: {error}"
            ));
            let zeros = vec![0u128; ret.native.size().div_ceil(size_of::<u128>()).max(1)];
            // SAFETY: `zeros` has room for the type, any of whose values may
            // be all zeros.
            NativeOutcome::Return(unsafe { Value::read(&ret.native, zeros.as_ptr().cast()) })
        }
    }
}

/// The handle of a frontend's object value: `None` for a null object, and
/// for a value that is none.
pub(crate) fn handle_of(value: &XurValue) -> Option<SharedObjectHandle> {
    let XurValue::Native(native) = value else {
        return None;
    };
    #[cfg(feature = "hao-runtime")]
    if let Some(handle) =
        native.with(|object: &crate::stub::coreclr::ManagedObject| object.handle().cloned())
    {
        return handle;
    }
    #[cfg(feature = "mono")]
    if let Some(handle) =
        native.with(|object: &crate::stub::mono::MonoObject| object.handle().cloned())
    {
        return handle;
    }
    None
}

#[cfg(not(all(feature = "hao-runtime", feature = "mono")))]
const NO_OBJECTS: &str = "this build has no objects of the attached runtime";

/// The object in `handle` as one of the frontend for `backend`.
pub(crate) fn object(
    cx: &dyn ConvertCx,
    backend: Backend,
    handle: ObjectHandle,
) -> Result<XurValue, String> {
    let value = match backend {
        #[cfg(feature = "hao-runtime")]
        Backend::CoreClr => {
            into_value(cx, in_handle::<crate::stub::coreclr::ManagedObject>(handle))
        }
        #[cfg(feature = "mono")]
        Backend::Mono => into_value(cx, in_handle::<crate::stub::mono::MonoObject>(handle)),
        #[cfg(not(feature = "hao-runtime"))]
        Backend::CoreClr => return Err(NO_OBJECTS.to_owned()),
        #[cfg(not(feature = "mono"))]
        Backend::Mono => return Err(NO_OBJECTS.to_owned()),
    };
    value.map_err(|error| error.message().to_owned())
}
