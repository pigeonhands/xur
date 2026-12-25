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
//! `at` (dynamic) or `bind_at::<fn(..) -> ..>` (typed); the caller guarantees
//! the address and the declared signature match (see [`builder_at_addr`]).
//!
//! A library is opened with `open` (and friends). A [`Func`] is described
//! either by [`bind`](Lib)'s `fn(..) -> ..` turbofish (each type mapped to a
//! native type automatically) or with a runtime [builder](Builder) —
//! `arg`/`ret`/`conv`/`variadic` — then `build`. Each builder step returns a
//! new builder, so one partly described function can be finished two ways.
//! `Type`, `CallConv` and `Flavor` are reflected enums (`native::Type::I32`,
//! `native::CallConv::SysV64`), matched and passed by value.
//!
//! The native crate's handle types (`Library`/`Function`/`FunctionBuilder`) are
//! thread-safe and `Clone`, so they are wrapped in thin opaque xur objects.
//! Calling is `unsafe` FFI. A `str` argument is copied to a NUL-terminated C
//! buffer that lives only for the call; a `bytes` argument is the script's
//! own buffer, locked for the call, so what the function writes there the
//! script sees. An integer argument must fit its declared native width, and
//! a `bool` is C's one-byte `bool`.
//!
//! Struct types are built with `struct_type` ([`StructBuilder`]) and struct
//! values are [`StructValue`]s. Loaded libraries and symbols are found, with
//! nothing opened, by the functions in `library.rs`. A [`Signature`] is a
//! value of its own (`signature.rs`), and `memory.rs` reads and writes one
//! native value at an address. A [`Callback`] (`callback.rs`) is a function
//! pointer that runs a script function, for native code that takes one.

mod call_stub;
mod callback;
mod library;
mod marshal;
mod memory;
mod signature;
mod structs;

use std::os::raw::c_void;

use facet::Facet;
use xur_resolve::RtType;
use xur_runtime::convert::ConvertCx;
use xur_runtime::marshal::{FromArg, Raise};
use xur_runtime::registry::RawSig;
use xur_runtime::{Context, OptionalArg, Registry, RunResult, RuntimeError, Value};

use ::native as ffi;
use xur_runtime::TypeDesc;

pub use call_stub::CallStub;
pub use callback::Callback;
pub use library::{Address, ModuleInfo};
use marshal::{do_call, is_bool, rt_to_native_type};
pub use signature::{Signature, SignatureBuilder};
pub use structs::{StructBuilder, StructValue};

/// An opened native library.
#[derive(Facet, Clone)]
#[facet(opaque)]
pub struct Lib(ffi::Library);

/// A callable native function with a fixed signature (from [`Builder`]'s
/// `build`, or a `bind` turbofish).
#[derive(Facet, Clone)]
#[facet(opaque)]
pub struct Func {
    function: ffi::Function,
    /// Whether the function was declared to return `bool`, which C returns
    /// as a byte.
    returns_bool: bool,
}

impl Func {
    /// A function whose return value is shown as its native type says.
    fn new(function: ffi::Function) -> Self {
        Func {
            function,
            returns_bool: false,
        }
    }
}

/// A function signature under construction (`arg`/`ret`/`conv`/`variadic`).
/// Each step leaves the builder it was called on as it was and returns a new
/// one.
#[derive(Facet, Clone)]
#[facet(opaque)]
pub struct Builder(ffi::FunctionBuilder);

impl std::fmt::Display for Lib {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Library")
    }
}

impl std::fmt::Display for Func {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Function {}", self.function.signature())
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
    // SAFETY: only records the address; calling the built function is where
    // the contract above applies.
    Builder(unsafe { ffi::Function::builder_at(addr as *const c_void) })
}

/// Declares `params` and `ret` on `builder` and builds the typed function.
fn typed_function(
    mut builder: ffi::FunctionBuilder,
    params: &[RtType],
    ret: &RtType,
) -> Result<Func, String> {
    for param in params {
        builder = builder.arg(rt_to_native_type(param).map_err(|e| e.to_string())?);
    }
    let function = builder
        .ret(rt_to_native_type(ret).map_err(|e| e.to_string())?)
        .build()
        .map_err(|e| e.to_string())?;
    Ok(Func {
        function,
        returns_bool: is_bool(ret),
    })
}

/// A typed callable [`Func`] for a bare code address: `params`/`ret` are the xur
/// [`RtType`]s of a `fn(A, ..) -> R` signature, each mapped to its native type.
/// Same safety contract as [`builder_at_addr`].
pub fn func_at_addr(addr: usize, params: &[RtType], ret: &RtType) -> Result<Func, String> {
    typed_function(builder_at_addr(addr).0, params, ret)
}

/// A typed callable [`Func`] for a resolved library symbol: like [`func_at_addr`]
/// but resolving `name` in `lib` first. Shared by the `bind` method.
fn func_in_lib(
    lib: &ffi::Library,
    name: &str,
    params: &[RtType],
    ret: &RtType,
) -> Result<Func, String> {
    typed_function(lib.function(name).map_err(|e| e.to_string())?, params, ret)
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

/// What `call` and `call_variadic` take: one value per native argument.
fn call_arguments() -> TypeDesc {
    TypeDesc::union([
        TypeDesc::INT,
        TypeDesc::FLOAT,
        TypeDesc::of::<bool>(),
        TypeDesc::STR,
        TypeDesc::BYTES,
        TypeDesc::PTR,
        TypeDesc::Shape(<StructValue as facet::Facet>::SHAPE),
        TypeDesc::Shape(<Callback as facet::Facet>::SHAPE),
    ])
}

/// What `call` and `call_variadic` return, by the function's return type.
fn call_result() -> TypeDesc {
    TypeDesc::union([
        TypeDesc::INT,
        TypeDesc::FLOAT,
        TypeDesc::of::<bool>(),
        TypeDesc::PTR,
        TypeDesc::Shape(<StructValue as facet::Facet>::SHAPE),
        TypeDesc::UNIT,
    ])
}

pub(crate) fn register(registry: &Registry) {
    let mut m = registry.module("std::native");
    // `Type`, `CallConv` and `Flavor` are reflected enums: `native::Type::I32`,
    // `native::CallConv::SysV64`, matched and passed by value.
    m.ty::<ffi::Type>()
        // Whether the type is an integer or a pointer.
        .method("is_integer", |ty: &ffi::Type| ty.is_integer())
        .method("is_float", |ty: &ffi::Type| ty.is_float())
        .method("is_signed", |ty: &ffi::Type| ty.is_signed())
        // The integer types as wide as a pointer in this process.
        .function("isize", ffi::Type::isize)
        .function("usize", ffi::Type::usize)
        // The size and alignment of a value of the type under `model`, the
        // data model of this process when not given.
        .named_method(
            "layout",
            &["model"],
            |ty: &ffi::Type, model: OptionalArg<ffi::DataModel>| -> ffi::Layout {
                ty.layout(model.0.unwrap_or(ffi::DataModel::host()))
            },
        );
    registry.converter(
        <ffi::Struct as facet::Facet>::SHAPE,
        structs::struct_description,
    );
    m.ty::<ffi::Layout>();
    m.ty::<ffi::DataModel>()
        .function("host", ffi::DataModel::host)
        .function("x86_64", || ffi::DataModel::X86_64)
        .function("i386_sysv", || ffi::DataModel::I386_SYSV)
        .function("i386_windows", || ffi::DataModel::I386_WINDOWS);
    m.ty::<ffi::CallConv>()
        // The C calling convention of this process.
        .function("host", ffi::CallConv::default)
        .method("bits", |conv: &ffi::CallConv| conv.bits())
        .method("allows_variadic", |conv: &ffi::CallConv| {
            conv.allows_variadic()
        })
        // How many integer and float arguments go in registers, and how
        // many registers a returned value may take.
        .method("int_arg_count", |conv: &ffi::CallConv| conv.int_arg_count())
        .method("float_arg_count", |conv: &ffi::CallConv| {
            conv.float_arg_count()
        })
        .method("int_ret_count", |conv: &ffi::CallConv| conv.int_ret_count())
        .method("float_ret_count", |conv: &ffi::CallConv| {
            conv.float_ret_count()
        })
        // The bytes of stack a caller reserves for the callee's register
        // arguments, and the bytes below the stack pointer a leaf function
        // may use.
        .method("shadow_space", |conv: &ffi::CallConv| conv.shadow_space())
        .method("red_zone", |conv: &ffi::CallConv| conv.red_zone());
    m.ty::<ffi::abi::Flavor>()
        // The flavor of this process: the rules its own compiler follows.
        .function("host", ffi::abi::Flavor::host)
        .named_method(
            "data_model",
            &["conv"],
            |flavor: &ffi::abi::Flavor, conv: ffi::CallConv| -> ffi::DataModel {
                flavor.data_model(conv)
            },
        );
    m
        // Open a library by name/path. `open` dlopens it (unsafe: running a
        // library's initializers can do anything); `loaded` finds one already
        // loaded; `current` is the main program itself.
        .named_function(
            "open",
            &["path"],
            |path: xur_runtime::XurStr| -> Result<Lib, String> {
                // SAFETY: loading runs the library's initializers, which is
                // what the script asked for by naming it.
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
    m.named_function("at", &["addr"], |addr: Address| -> Builder {
        builder_at_addr(addr.0)
    })
    .named_function(
        "bind_at",
        &["addr", "signature"],
        |addr: Address, sig: FnSig| -> Raise<Func> {
            Raise(func_at_addr(addr.0, &sig.params, &sig.ret).map_err(RuntimeError::new))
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
                l.0.function(&*name).map(Builder).map_err(|e| e.to_string())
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
    library::register(&mut m);
    library::register_library_methods(&mut m);
    structs::register(&mut m);
    memory::register(&mut m);

    {
        let mut b = m.ty::<Builder>();
        b.named_method("arg", &["ty"], |b: &Builder, ty: ffi::Type| -> Builder {
            Builder(b.0.clone().arg(ty))
        })
        .named_method(
            "args",
            &["types"],
            |b: &Builder, types: Vec<ffi::Type>| -> Builder { Builder(b.0.clone().args(types)) },
        )
        .named_method("ret", &["ty"], |b: &Builder, ty: ffi::Type| -> Builder {
            Builder(b.0.clone().ret(ty))
        })
        .named_method(
            "conv",
            &["conv"],
            |b: &Builder, conv: ffi::CallConv| -> Builder { Builder(b.0.clone().conv(conv)) },
        )
        .method("variadic", |b: &Builder| -> Builder {
            Builder(b.0.clone().variadic())
        })
        // Which platform's compiler built the function, where that changes
        // how a struct is passed or returned.
        .named_method(
            "flavor",
            &["flavor"],
            |b: &Builder, flavor: ffi::abi::Flavor| -> Builder {
                Builder(b.0.clone().flavor(flavor))
            },
        )
        // Call through `stub`, taking its signature and flavor.
        .named_method(
            "call_stub",
            &["stub"],
            |b: &Builder, stub: CallStub| -> Builder { Builder(b.0.clone().call_stub(stub.0)) },
        )
        // A C++ member function under the Microsoft ABI: `this` goes before
        // the hidden pointer a struct is returned through.
        .method("this_before_hidden_return", |b: &Builder| -> Builder {
            Builder(b.0.clone().this_before_hidden_return())
        })
        // Record the OS error code as each call returns, for
        // `native::last_os_error()`.
        .method("capture_os_error", |b: &Builder| -> Builder {
            Builder(b.0.clone().capture_os_error())
        })
        // Check the signature and freeze it into a callable `Function`.
        .method("build", |b: &Builder| -> Result<Func, String> {
            b.0.clone()
                .build()
                .map(Func::new)
                .map_err(|e| e.to_string())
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
                .rest("args", call_arguments())
                .returns(call_result()),
            |cx: &mut dyn Context, args: &[Value]| do_call(cx, args, false),
        )
        // A variadic C function (declared with `.variadic()`): the fixed
        // prefix follows the signature, the rest are passed by their type.
        .raw_method_sig(
            "call_variadic",
            RawSig::new()
                .rest("args", call_arguments())
                .returns(call_result()),
            |cx: &mut dyn Context, args: &[Value]| do_call(cx, args, true),
        )
        // The signature, shown as C would declare it, and the function's
        // code address.
        .method("signature", |f: &Func| -> Signature {
            Signature(f.function.signature().clone())
        })
        .method("address", |f: &Func| -> u64 {
            f.function.as_ptr() as usize as u64
        })
        // The library the function was resolved from; `None` for one at a
        // bare address.
        .method("library", |f: &Func| -> Option<Lib> {
            f.function.library().cloned().map(Lib)
        })
        .method("flavor", |f: &Func| -> ffi::abi::Flavor {
            f.function.flavor()
        })
        // The code the function is called through.
        .method("call_stub", |f: &Func| -> CallStub {
            CallStub(f.function.call_stub().clone())
        })
        // A builder that starts from this function: same address,
        // signature and flavor.
        .method("to_builder", |f: &Func| -> Builder {
            Builder(f.function.to_builder())
        })
        // A variadic function prepared for calls whose variadic arguments
        // have `types` (already promoted): it is then called with `call`,
        // taking the fixed arguments and these.
        .named_method(
            "with_variadic_types",
            &["types"],
            |f: &Func, types: Vec<ffi::Type>| -> Result<Func, String> {
                f.function
                    .with_variadic_types(types)
                    .map(|function| Func {
                        function,
                        returns_bool: f.returns_bool,
                    })
                    .map_err(|e| e.to_string())
            },
        );
    }
    signature::register(&mut m);
    callback::register(&mut m);
    call_stub::register(&mut m);
}
