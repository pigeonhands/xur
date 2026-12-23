//! Calls of a managed method by its entry point, with a script's arguments.
//!
//! An argument is passed in an integer slot. Script text is passed as a
//! managed string made for the call (see [`string`](super::string)), an
//! object like any other from then on. A script object is a GC handle, not
//! an address, and how it reaches the method depends on where it is:
//!
//! - as the first argument (the instance, for an instance method) it is read
//!   out of its handle inside managed code, so its address is never held
//!   where the collector could move the object away from it;
//! - anywhere else, and for a call returning a float or taking one, its
//!   address is read from the handle at the last moment before the call.
//!   That is exact on Mono and for one such object on a CoreCLR thread in
//!   cooperative mode. On any other CoreCLR thread a collection in the few
//!   instructions between the read and the method's entry would leave the
//!   method with a stale reference.
//!
//! A result that is an object comes back rooted in a handle, and a string
//! as a copy, both made before the thread leaves managed code.

use std::sync::Arc;

use hao_runtime::{ObjectHandle, Runtime};
use xur_runtime::{RuntimeError, Value};

use super::object::ObjectValue;
use super::rooted::Rooted;
use super::{RUNTIME, release};

/// A call's arguments, marshalled from script values.
#[derive(Default)]
pub(crate) struct Arguments {
    /// The first argument, when the script gave an object there (`None`
    /// inside for a null object).
    receiver: Option<Option<Arc<Rooted>>>,
    /// The other arguments' slots. An object's slot is filled in when the
    /// call is made.
    slots: Vec<u64>,
    /// The objects among them, each with the slot its address goes in.
    objects: Vec<(usize, Arc<Rooted>)>,
}

fn call_error(error: hao_runtime::Error) -> RuntimeError {
    RuntimeError::new(error.to_string())
}

fn runtime() -> Result<&'static Runtime, RuntimeError> {
    if !cfg!(target_arch = "x86_64") {
        return Err(RuntimeError::new("calls are only supported on x86_64"));
    }
    RUNTIME
        .get()
        .ok_or_else(|| RuntimeError::new("managed runtime not initialized"))
}

/// The address of `rooted`'s object right now, checked to be readable.
fn address_slot(rooted: &Rooted) -> Result<u64, RuntimeError> {
    let address = rooted
        .address()
        .map_err(|error| RuntimeError::new(format!("call arg: {error}")))?;
    hao_runtime::memory::check_readable(address, 8)
        .map_err(|error| RuntimeError::new(format!("call arg: {error}")))?;
    Ok(address as u64)
}

impl Arguments {
    /// Marshals script values into a call's arguments. `O` is the frontend's
    /// object type; a native value that is neither an `O` nor a decimal is
    /// an error. Text becomes a managed string, made now.
    pub(crate) fn marshal<O: ObjectValue>(values: &[Value]) -> Result<Self, RuntimeError> {
        let mut arguments = Self::default();
        for (index, value) in values.iter().enumerate() {
            match value {
                // A script integer is at most 64 bits wide, so this keeps them all.
                Value::Int(integer) => arguments.slots.push(integer.to_i128() as u64),
                Value::Bool(flag) => arguments.slots.push(u64::from(*flag)),
                Value::Float(float) => arguments.slots.push(float.as_f64() as u64),
                Value::Unit => arguments.slots.push(0),
                Value::Native(native) => {
                    #[cfg(feature = "xur-decimal")]
                    if let Some(halves) = native
                        .with(|decimal: &xur_std::decimal::XurDecimal| decimal.to_dotnet_regs())
                    {
                        arguments.slots.extend_from_slice(&halves);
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

    /// Adds the object argument at `index`: the receiver when it is the
    /// first, a slot otherwise.
    fn push_object(&mut self, index: usize, object: Option<Arc<Rooted>>) {
        match object {
            object if index == 0 => self.receiver = Some(object),
            None => self.slots.push(0),
            Some(rooted) => {
                self.objects.push((self.slots.len(), rooted));
                self.slots.push(0);
            }
        }
    }

    /// The slots after the receiver, each object's holding its address of
    /// this moment.
    fn slots_now(&self) -> Result<Vec<u64>, RuntimeError> {
        let mut slots = self.slots.clone();
        for (slot, rooted) in &self.objects {
            slots[*slot] = address_slot(rooted)?;
        }
        Ok(slots)
    }

    /// Every slot, the receiver's address first when there is one, each
    /// object's holding its address of this moment.
    fn all_slots_now(&self) -> Result<Vec<u64>, RuntimeError> {
        let mut slots = Vec::with_capacity(self.slots.len() + 1);
        match &self.receiver {
            Some(Some(receiver)) => slots.push(address_slot(receiver)?),
            Some(None) => slots.push(0),
            None => {}
        }
        slots.extend(self.slots_now()?);
        Ok(slots)
    }

    /// Calls `pointer` by the route for a receiver in a handle
    /// (`on_handle`) or for none (`plain`).
    fn call<T>(
        &self,
        on_handle: impl FnOnce(&Runtime, &ObjectHandle, &[u64]) -> hao_runtime::Result<T>,
        plain: impl FnOnce(&Runtime, &[u64]) -> hao_runtime::Result<T>,
    ) -> Result<T, RuntimeError> {
        let runtime = runtime()?;
        release::free_pending_here();
        let Some(receiver) = &self.receiver else {
            return plain(runtime, &self.slots_now()?).map_err(call_error);
        };
        // SAFETY: 0 is the handle for `null`, which owns nothing.
        let null = unsafe { ObjectHandle::from_raw(runtime, 0) };
        let handle = receiver.as_ref().map_or(&null, |rooted| rooted.handle());
        on_handle(runtime, handle, &self.slots_now()?).map_err(call_error)
    }

    /// Calls the method at `pointer`, which returns an integer or nothing.
    pub(crate) fn call_integer(&self, pointer: usize) -> Result<u64, RuntimeError> {
        // SAFETY (both routes): the script vouches that `pointer` is a
        // native-callable managed method taking these arguments.
        self.call(
            |runtime, receiver, slots| unsafe { runtime.call_on_handle(pointer, receiver, slots) },
            |runtime, slots| unsafe { runtime.try_call_integers(pointer, slots) },
        )
    }

    /// Calls the method at `pointer`, which returns an object, and roots
    /// the result (`None` for `null`).
    pub(crate) fn call_object(&self, pointer: usize) -> Result<Option<Arc<Rooted>>, RuntimeError> {
        // SAFETY (both routes): as for `call_integer`, for a method
        // returning an object reference.
        let handle = self.call(
            |runtime, receiver, slots| unsafe {
                runtime.call_on_handle_returning_handle(pointer, receiver, slots)
            },
            |runtime, slots| unsafe { runtime.call_returning_handle(pointer, slots) },
        )?;
        Ok(Rooted::from_handle(handle))
    }

    /// Calls the method at `pointer`, which returns a string, and copies
    /// the result (`None` for `null`).
    pub(crate) fn call_string(&self, pointer: usize) -> Result<Option<String>, RuntimeError> {
        // SAFETY (both routes): as for `call_integer`, for a method
        // returning a string.
        self.call(
            |runtime, receiver, slots| unsafe {
                runtime.call_on_handle_returning_string(pointer, receiver, slots)
            },
            |runtime, slots| unsafe { runtime.call_returning_string(pointer, slots) },
        )
    }

    /// Calls the method at `pointer`, which returns a float. Every object
    /// argument, the first included, is passed by its address.
    pub(crate) fn call_float(&self, pointer: usize) -> Result<f64, RuntimeError> {
        let runtime = runtime()?;
        release::free_pending_here();
        let slots = self.all_slots_now()?;
        // SAFETY: as for `call_integer`, for a method returning a float.
        unsafe { runtime.try_call_f64(pointer, &slots) }.map_err(call_error)
    }

    /// Calls the method at `pointer`, which returns nothing and takes these
    /// arguments followed by one `float`. Every object argument, the first
    /// included, is passed by its address.
    pub(crate) fn call_void_f32(&self, pointer: usize, value: f32) -> Result<(), RuntimeError> {
        let runtime = runtime()?;
        release::free_pending_here();
        let slots = self.all_slots_now()?;
        // SAFETY: the script vouches that `pointer` is a native-callable
        // method taking these arguments and then one `f32`.
        unsafe { runtime.try_call_void_f32(pointer, &slots, value) }.map_err(call_error)
    }

    /// As [`call_void_f32`](Self::call_void_f32), for a trailing `double`.
    pub(crate) fn call_void_f64(&self, pointer: usize, value: f64) -> Result<(), RuntimeError> {
        let runtime = runtime()?;
        release::free_pending_here();
        let slots = self.all_slots_now()?;
        // SAFETY: the script vouches that `pointer` is a native-callable
        // method taking these arguments and then one `f64`.
        unsafe { runtime.try_call_void_f64(pointer, &slots, value) }.map_err(call_error)
    }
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
        assert!(arguments.receiver.is_none());
        assert!(arguments.objects.is_empty());
        assert_eq!(arguments.slots, [u64::MAX, u64::MAX, 1, 0]);
        assert_eq!(arguments.all_slots_now().unwrap(), arguments.slots);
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
        assert!(matches!(arguments.receiver, Some(None)));
        assert_eq!(arguments.slots, [7, 0]);
        assert_eq!(arguments.all_slots_now().unwrap(), [0, 7, 0]);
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
