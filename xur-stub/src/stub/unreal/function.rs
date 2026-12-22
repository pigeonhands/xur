//! The `UFunction` script type.

use std::ffi::c_void;
use std::ptr::NonNull;

use xur_runtime::registry::{ModuleBuilder, RawSig};
use xur_runtime::{TypeDesc, Value};

use super::property::*;
use super::types::*;
use super::{Error, PROCESS_EVENT, err, get_sdk, sdk_ref};

pub(super) fn register(m: &mut ModuleBuilder<'_>) {
    m.ty_named::<XurUnrealFunction>("UFunction")
        .named_function("name", &["f"], |f: &XurUnrealFunction| -> String {
            let sdk = get_sdk().expect("SDK not initialized");
            unrealkit::UFunction::new(f.0, &sdk.names).name()
        })
        .named_function("full_name", &["f"], |f: &XurUnrealFunction| -> String {
            let sdk = get_sdk().expect("SDK not initialized");
            unrealkit::UFunction::new(f.0, &sdk.names).full_name()
        })
        .named_function("num_params", &["f"], |f: &XurUnrealFunction| -> i64 {
            let sdk = get_sdk().expect("SDK not initialized");
            unrealkit::UFunction::new(f.0, &sdk.names).num_params() as i64
        })
        .named_function("params_size", &["f"], |f: &XurUnrealFunction| -> i64 {
            let sdk = get_sdk().expect("SDK not initialized");
            unrealkit::UFunction::new(f.0, &sdk.names).params_size() as i64
        })
        .named_function("flags", &["f"], |f: &XurUnrealFunction| -> i64 {
            let sdk = get_sdk().expect("SDK not initialized");
            unrealkit::UFunction::new(f.0, &sdk.names).function_flags() as i64
        })
        .named_function("native_ptr", &["f"], |f: &XurUnrealFunction| -> i64 {
            let sdk = get_sdk().expect("SDK not initialized");
            unrealkit::UFunction::new(f.0, &sdk.names).native_func_ptr() as usize as i64
        })
        .named_function("ptr", &["f"], |f: &XurUnrealFunction| -> i64 {
            f.0 as usize as i64
        })
        .method(
            "signature",
            |this: &XurUnrealFunction| -> Result<String, Error> {
                let sdk = sdk_ref()?;
                let func = unrealkit::UFunction::new(this.0, &sdk.names);
                Ok(func.signature())
            },
        )
        .method(
            "params",
            |this: &XurUnrealFunction| -> Result<Vec<XurUnrealProperty>, Error> {
                let sdk = sdk_ref()?;
                let func = unrealkit::UFunction::new(this.0, &sdk.names);
                Ok(func.params().map(|p| XurUnrealProperty(p.ptr())).collect())
            },
        )
        .named_method(
            "hook",
            &["detour_addr"],
            |this: &XurUnrealFunction, detour_addr: i64| -> Result<i64, Error> {
                let detour = usize::try_from(detour_addr).map_err(|_| Error::OutOfRange)?;
                let sdk = sdk_ref()?;
                let func = unrealkit::UFunction::new(this.0, &sdk.names);
                let native = NonNull::new(func.native_func_ptr() as *mut c_void)
                    .ok_or(Error::NoNativePointer)?;
                let detour = NonNull::new(detour as *mut c_void).ok_or(Error::OutOfRange)?;
                // SAFETY: `native` is the UFunction's native function, and
                // the script vouches that the detour address is a
                // function of the same signature.
                let mut hook = unsafe {
                    hooking::HookBuilder::at(native)
                        .with_writer(crate::stub::native_hook::hook_writer())
                        .detour_raw(detour)
                }
                .map_err(|e| Error::Hook(e.to_string()))?;
                // SAFETY: as above; the hook's code is never freed (it is
                // leaked below), so a call running it stays valid.
                unsafe { hook.apply_hook() }.map_err(|e| Error::Hook(e.to_string()))?;
                let original = hook.original_function().as_ptr() as usize;
                hook.leak();
                Ok(original as i64)
            },
        )
        .raw_method_sig(
            "invoke",
            RawSig::new()
                .param("obj", TypeDesc::of::<XurUnrealObject>())
                .rest("params", property_input())
                .returns(TypeDesc::union([
                    TypeDesc::of::<bool>(),
                    TypeDesc::of::<i64>(),
                    TypeDesc::of::<f64>(),
                    TypeDesc::STR,
                    TypeDesc::BYTES,
                    TypeDesc::option(TypeDesc::of::<XurUnrealObject>()),
                    TypeDesc::UNIT,
                ])),
            |cx, args| {
                if args.len() < 2 {
                    return Err(err("`invoke` takes (obj: UObject, ...params)"));
                }
                let this = extract_ufunction(&args[0])?;
                let obj = extract_uobject(&args[1])?;
                let pe = PROCESS_EVENT
                    .get()
                    .ok_or_else(|| err("ProcessEvent not set — call set_process_event() first"))?;
                let sdk = get_sdk()?;
                let func = unrealkit::UFunction::new(this.0, &sdk.names);

                let mut params_buf = func.alloc_params();

                let input_params: Vec<_> = func.input_params().collect();
                for (i, prop) in input_params.iter().enumerate() {
                    if let Some(arg_val) = args.get(i + 2) {
                        let pv = xur_to_property_value(cx, arg_val)?;
                        unsafe { prop.write(params_buf.as_mut_ptr(), &pv) };
                    }
                }

                unsafe { pe(obj.0, func.ptr(), params_buf.as_mut_ptr()) };

                if let Some(ret_prop) = func.return_param() {
                    let pv = unsafe { ret_prop.read(params_buf.as_ptr()) };
                    property_value_to_xur(cx, pv)
                } else {
                    Ok(Value::Unit)
                }
            },
        );
}
