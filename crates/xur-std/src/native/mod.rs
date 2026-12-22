//! `std::native`: call functions in a native shared library (`.so`/`.dll`/
//! `.dylib`) directly from a script, via the [native](https://docs.rs/native)
//! crate's runtime-signature FFI.
//!
//! ```text
//! use std::native;
//! let libc = native::open("libc.so.6")?;
//!
//! // typed: the signature is the turbofish, mapped to native types for you
//! let strlen = libc.bind::<fn(str) -> u64>("strlen");
//! io::println("strlen = {}", strlen.call("hello"));      // 5
//!
//! // dynamic: the signature is built at runtime from native::Type values
//! let pow = libc.function("pow")?
//!     .arg(native::Type::F64).arg(native::Type::F64).ret(native::Type::F64)
//!     .build()?;
//! io::println("pow(2, 10) = {}", pow.call(2.0, 10.0));   // 1024.0
//!
//! // a bare code address (no library symbol) — e.g. a hook trampoline from
//! // std::stub::hooking — in the same two forms:
//! let f = native::at(addr).arg(native::Type::F64).ret(native::Type::F64).build()?;
//! let g = native::bind_at::<fn(f64) -> f64>(addr);
//! ```
//!
//! A function with no library symbol — a bare code address — is called with
//! [`at`] (dynamic) or `bind_at::<fn(..) -> ..>` (typed); the caller guarantees
//! the address and the declared signature match (see [`builder_at_addr`]).
//!
//! A library is opened with [`open`] (and friends). A `Function` is described
//! either by [`bind`](Lib)'s `fn(..) -> ..` turbofish (each type mapped to a
//! native type automatically) or with a runtime [builder](Builder) —
//! `arg`/`ret`/`conv`/`variadic` — then `build`. `Type` and `CallConv` are
//! reflected enums (`native::Type::I32`, `native::CallConv::SysV64`), matched
//! and passed by value.
//!
//! The native crate's handle types (`Library`/`Function`/`FunctionBuilder`) are
//! thread-safe (`Arc`-backed, `Clone`), so they are wrapped in thin opaque xur
//! objects — no cross-boundary lifetime games as with `re::dotnet::vm`. Calling
//! is `unsafe` FFI: marshalling a `str` argument allocates a NUL-terminated C
//! buffer that lives only for the call.

mod marshal;

use std::os::raw::c_void;
use std::sync::{Arc, Mutex};

use facet::Facet;
use xur_resolve::RtType;
use xur_runtime::convert::ConvertCx;
use xur_runtime::marshal::{FromArg, Raise};
use xur_runtime::registry::RawSig;
use xur_runtime::{Context, Registry, RunResult, RuntimeError, Value};

use marshal::{do_call, rt_to_native_type};

use ::native as ffi;
use xur_runtime::TypeDesc;

// SAFETY: `FunctionBuilder` is only `!Send`/`!Sync` because it carries a resolved
// symbol as a raw pointer; that is a code address plus immutable type descriptors,
// sound to move or share across threads as long as the library stays loaded (the
// built `Function` holds the `Library` that keeps it so). Scripts control their
// own threading — the same trade-off `Function` itself already makes upstream.
unsafe impl Send for Builder {}
unsafe impl Sync for Builder {}

/// Wraps a `FunctionBuilder` as a shareable xur value. The `Arc<Mutex<..>>` holds
/// a `!Send` builder, which is sound to share here for the reason given on the
/// `unsafe impl Send for Builder` above (and the wrapper is that `Send`/`Sync`).
#[allow(clippy::arc_with_non_send_sync)]
fn builder(fb: ffi::FunctionBuilder) -> Builder {
    Builder(Arc::new(Mutex::new(Some(fb))))
}

/// A native signature as `(Arg, ...) -> Ret` text (`Type` has no `Display`).
fn sig_text(sig: &ffi::Signature) -> String {
    let args: Vec<String> = sig.args().iter().map(|t| format!("{t:?}")).collect();
    let variadic = if sig.is_variadic() { ", ..." } else { "" };
    format!("({}{}) -> {:?}", args.join(", "), variadic, sig.ret())
}

/// An opened native library.
#[derive(Facet, Clone)]
#[facet(opaque)]
pub struct Lib(ffi::Library);

/// A callable native function with a fixed signature (from [`Builder::build`]).
#[derive(Facet, Clone)]
#[facet(opaque)]
pub struct Func(ffi::Function);

/// A function signature under construction (`arg`/`ret`/`conv`/`variadic`).
#[derive(Facet, Clone)]
#[facet(opaque)]
pub struct Builder(Arc<Mutex<Option<ffi::FunctionBuilder>>>);

impl std::fmt::Display for Lib {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Library")
    }
}

impl std::fmt::Display for Func {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Function {}", sig_text(self.0.signature()))
    }
}

impl std::fmt::Display for Builder {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("FunctionBuilder")
    }
}

/// A [`Builder`] for a function at a bare code address (e.g. a hook trampoline
/// from `std::stub::hooking`), rather than a resolved library symbol. The
/// signature is then declared with `arg`/`ret`/`conv` as usual.
///
/// # Safety contract
/// This is `unsafe` in spirit: the caller guarantees `addr` is the entry point of
/// a real function and that the signature it goes on to declare matches that
/// function's actual signature and calling convention. A mismatch is undefined
/// behaviour, exactly as with a wrong `arg`/`ret` on a resolved symbol.
pub fn builder_at_addr(addr: usize) -> Builder {
    builder(unsafe { ffi::Function::builder_at(addr as *const c_void) })
}

/// A typed callable [`Func`] for a bare code address: `params`/`ret` are the xur
/// [`RtType`]s of a `fn(A, ..) -> R` signature, each mapped to its native type.
/// Same safety contract as [`builder_at_addr`].
pub fn func_at_addr(addr: usize, params: &[RtType], ret: &RtType) -> Result<Func, String> {
    let mut fb = unsafe { ffi::Function::builder_at(addr as *const c_void) };
    for p in params {
        fb = fb.arg(rt_to_native_type(p).map_err(|e| e.to_string())?);
    }
    let func = fb
        .ret(rt_to_native_type(ret).map_err(|e| e.to_string())?)
        .build()
        .map_err(|e| e.to_string())?;
    Ok(Func(func))
}

/// A typed callable [`Func`] for a resolved library symbol: like [`func_at_addr`]
/// but resolving `name` in `lib` first. Shared by the `bind` method.
fn func_in_lib(
    lib: &ffi::Library,
    name: &str,
    params: &[RtType],
    ret: &RtType,
) -> Result<Func, String> {
    let mut fb = lib.function(name).map_err(|e| e.to_string())?;
    for p in params {
        fb = fb.arg(rt_to_native_type(p).map_err(|e| e.to_string())?);
    }
    let func = fb
        .ret(rt_to_native_type(ret).map_err(|e| e.to_string())?)
        .build()
        .map_err(|e| e.to_string())?;
    Ok(Func(func))
}

/// A function signature supplied by a `::<fn(A, ..) -> R>` turbofish, read from
/// the call's type arguments rather than a value argument. As a function/method
/// parameter it is *injected* — the caller passes no value for it — which is
/// what lets `bind`/`bind_at`/`Hook.original_fn` take a signature turbofish and
/// still be ordinary typed functions instead of `raw`.
pub struct FnSig {
    /// The parameter types, in order.
    pub params: Vec<RtType>,
    /// The return type.
    pub ret: RtType,
}

impl FromArg for FnSig {
    // Injected, not consumed from the argument list: it reads the turbofish.
    const REQUIRED: bool = false;
    fn type_desc() -> TypeDesc {
        // Shown as a bare function type `fn` — it is the `fn(..) -> ..` turbofish,
        // supplied as a type argument rather than a value.
        TypeDesc::Callback {
            ret: Box::new(TypeDesc::Unknown),
        }
    }
    fn from_arg(cx: &dyn ConvertCx, _value: Option<&Value>) -> RunResult<Self> {
        let (params, ret) = cx
            .type_args()
            .first()
            .and_then(|t| t.fn_signature())
            .ok_or_else(|| {
                RuntimeError::new("needs a function-type turbofish, e.g. ::<fn(A, ..) -> R>")
            })?;
        Ok(FnSig {
            params: params.to_vec(),
            ret: ret.clone(),
        })
    }
}

pub(crate) fn register(registry: &Registry) {
    let mut m = registry.module("std::native");
    // `Type` and `CallConv` are reflected enums: `native::Type::I32`,
    // `native::CallConv::SysV64`, matched and passed by value.
    m.ty::<ffi::Type>();
    m.ty::<ffi::CallConv>();
    m
        // Open a library by name/path. `open` dlopens it (unsafe: running a
        // library's initializers can do anything); `loaded` finds one already
        // loaded; `current` is the main program itself.
        .named_function(
            "open",
            &["path"],
            |path: xur_runtime::XurStr| -> Result<Lib, String> {
                unsafe { ffi::Library::open(&*path) }
                    .map(Lib)
                    .map_err(|e| e.to_string())
            },
        )
        .named_function(
            "loaded",
            &["path"],
            |path: xur_runtime::XurStr| -> Result<Lib, String> {
                ffi::Library::loaded(&*path)
                    .map(Lib)
                    .map_err(|e| e.to_string())
            },
        )
        .function("current", || -> Result<Lib, String> {
            ffi::Library::current().map(Lib).map_err(|e| e.to_string())
        });

    // Bare-address callers (no library symbol): `at` builds a dynamic `Builder`
    // at `addr`, `bind_at` a typed `Func` from a `fn(..) -> ..` turbofish. For
    // calling a raw code address such as a hook trampoline — see the safety
    // contract on `builder_at_addr`.
    m.named_function("at", &["addr"], |addr: i64| -> Builder {
        builder_at_addr(addr as usize)
    })
    .named_function(
        "bind_at",
        &["addr", "signature"],
        |addr: i64, sig: FnSig| -> Raise<Func> {
            Raise(func_at_addr(addr as usize, &sig.params, &sig.ret).map_err(RuntimeError::new))
        },
    );

    {
        let mut lib = m.ty::<Lib>();
        // Typed form: the signature is the `fn(..) -> ..` turbofish, injected as a
        // `FnSig` parameter (read from the call's type arguments). Each param and
        // the return `RtType` maps to a native `Type`, so the call site needs no
        // `.arg()`/`.ret()` chain. Sugar for `function(name)?.arg(..).ret(..).build()`,
        // so it returns the same recoverable `Result` that chain does (a missing
        // symbol or an un-representable type is an `Err` a script can handle); a
        // *malformed* turbofish (missing, or not a `fn(..) -> ..`) is a bug and
        // raises earlier, in `FnSig`'s own argument conversion.
        lib.named_method(
            "bind",
            &["name", "signature"],
            |l: &Lib, name: xur_runtime::XurStr, sig: FnSig| -> Result<Func, String> {
                func_in_lib(&l.0, &name, &sig.params, &sig.ret)
            },
        )
        .named_method(
            "function",
            &["name"],
            |l: &Lib, name: xur_runtime::XurStr| -> Result<Builder, String> {
                l.0.function(&*name).map(builder).map_err(|e| e.to_string())
            },
        )
        // The raw address of a symbol, as an integer.
        .named_method(
            "symbol",
            &["name"],
            |l: &Lib, name: xur_runtime::XurStr| -> Result<u64, String> {
                l.0.get_ptr(&*name)
                    .map(|p| p.as_ptr() as usize as u64)
                    .map_err(|e| e.to_string())
            },
        );
    }

    {
        let mut b = m.ty::<Builder>();
        b.named_method("arg", &["ty"], |b: &Builder, ty: ffi::Type| -> Builder {
            let mut g = b.0.lock().unwrap();
            if let Some(fb) = g.take() {
                *g = Some(fb.arg(ty));
            }
            drop(g);
            b.clone()
        })
        .named_method(
            "args",
            &["types"],
            |b: &Builder, types: Vec<ffi::Type>| -> Builder {
                let mut g = b.0.lock().unwrap();
                if let Some(fb) = g.take() {
                    *g = Some(fb.args(types));
                }
                drop(g);
                b.clone()
            },
        )
        .named_method("ret", &["ty"], |b: &Builder, ty: ffi::Type| -> Builder {
            let mut g = b.0.lock().unwrap();
            if let Some(fb) = g.take() {
                *g = Some(fb.ret(ty));
            }
            drop(g);
            b.clone()
        })
        .named_method(
            "conv",
            &["conv"],
            |b: &Builder, conv: ffi::CallConv| -> Builder {
                let mut g = b.0.lock().unwrap();
                if let Some(fb) = g.take() {
                    *g = Some(fb.conv(conv));
                }
                drop(g);
                b.clone()
            },
        )
        .method("variadic", |b: &Builder| -> Builder {
            let mut g = b.0.lock().unwrap();
            if let Some(fb) = g.take() {
                *g = Some(fb.variadic());
            }
            drop(g);
            b.clone()
        })
        // Resolve the symbol and freeze the signature into a callable `Function`.
        .method("build", |b: &Builder| -> Result<Func, String> {
            let fb =
                b.0.lock()
                    .unwrap()
                    .clone()
                    .ok_or_else(|| "the builder is empty".to_string())?;
            fb.build().map(Func).map_err(|e| e.to_string())
        });
    }

    {
        let mut f = m.ty::<Func>();
        // Call the function: arguments are marshalled by its fixed signature
        // (a `str` becomes a C string for the call). Raw, so it is variadic in
        // arity at the script level.
        f.raw_method_sig(
            "call",
            RawSig::new()
                .rest(
                    "args",
                    TypeDesc::union([
                        TypeDesc::INT,
                        TypeDesc::FLOAT,
                        TypeDesc::STR,
                        TypeDesc::BYTES,
                        TypeDesc::PTR,
                    ]),
                )
                .returns(TypeDesc::union([
                    TypeDesc::INT,
                    TypeDesc::FLOAT,
                    TypeDesc::PTR,
                    TypeDesc::UNIT,
                ])),
            |_cx: &mut dyn Context, args: &[Value]| do_call(args, false),
        )
        // A variadic C function (declared with `.variadic()`): the fixed
        // prefix follows the signature, the rest are passed by their type.
        .raw_method_sig(
            "call_variadic",
            RawSig::new()
                .rest(
                    "args",
                    TypeDesc::union([
                        TypeDesc::INT,
                        TypeDesc::FLOAT,
                        TypeDesc::STR,
                        TypeDesc::BYTES,
                        TypeDesc::PTR,
                    ]),
                )
                .returns(TypeDesc::union([
                    TypeDesc::INT,
                    TypeDesc::FLOAT,
                    TypeDesc::PTR,
                    TypeDesc::UNIT,
                ])),
            |_cx: &mut dyn Context, args: &[Value]| do_call(args, true),
        )
        // The signature as text, and the function's code address.
        .method("signature", |f: &Func| -> String {
            sig_text(f.0.signature())
        })
        .method("address", |f: &Func| -> u64 {
            f.0.as_ptr() as usize as u64
        });
    }
}
