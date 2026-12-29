//! `std::jit`: driving the engine's JIT compiler from scripts.
//!
//! The VM has a Cranelift JIT. These functions let a script ask what it makes
//! of a function, force it to compile one, and — the reverse-engineering piece
//! — lift a *pure scalar kernel* out as a standalone, position-independent
//! machine-code blob usable as a shellcode payload.
//!
//! ```text
//! fn add(a: i64, b: i64) -> i64 { a + b }
//!
//! jit::available()        // true in a VM built with the `jit` feature
//! jit::explain(add)       // [ { name: "add", compilable: true, reason: None } ]
//! jit::compile(add)       // true — now has native code
//! jit::eligible(add)      // true — a pure scalar kernel, so standalone-emittable
//! jit::code(add)          // Ok(<bytes>) — raw host machine code, PIC
//! jit::signature(add)     // Ok("extern \"C\" fn(i64, i64) -> i64")
//! ```
//!
//! A function reached through a value with no body (a closure or a native
//! callback) has no bytecode to compile: `explain`/`compile`/`eligible` report
//! nothing or `false`, and `code`/`signature` return an `Err`.

use facet::Facet;
use xur_runtime::convert::into_value;
use xur_runtime::registry::{RawSig, XurType};
use xur_runtime::{Context, Registry, RunResult, RuntimeError, TypeDesc, Value};

use crate::result;

/// The JIT's verdict on one function, as `jit::explain` gives it. Projected
/// from the runtime's [`JitVerdict`](xur_runtime::JitVerdict).
#[derive(Facet, Clone)]
pub struct Verdict {
    /// The function's path, such as `math::div`.
    pub name: String,
    /// Whether the JIT would compile it to native code.
    pub compilable: bool,
    /// Why it isn't compilable, when it isn't; `None` when it is.
    pub reason: Option<String>,
}

pub(crate) fn register(registry: &Registry) {
    registry.lazy_module("std::jit", |module| {
        module
            .raw_function_sig(
                "available",
                RawSig::new().returns(TypeDesc::of::<bool>()),
                |cx, _args| Ok(Value::Bool(cx.jit_available())),
            )
            .raw_function_sig(
                "explain",
                RawSig::new()
                    .param("f", TypeDesc::callback(TypeDesc::Unknown))
                    .returns(TypeDesc::list(TypeDesc::of::<Verdict>()))
                    .lsp(XurType::list_named("Verdict")),
                |cx, args| {
                    let value = one_function(args, "explain")?;
                    let info = cx.fn_info(value).ok_or_else(|| expects("explain"))?;
                    let verdicts: Vec<Verdict> = match info.def {
                        Some(def) => cx.jit_explain(def).into_iter().map(project).collect(),
                        None => Vec::new(),
                    };
                    into_value(cx, verdicts)
                },
            )
            .raw_function_sig(
                "compile",
                RawSig::new()
                    .param("f", TypeDesc::callback(TypeDesc::Unknown))
                    .returns(TypeDesc::of::<bool>()),
                |cx, args| {
                    let value = one_function(args, "compile")?;
                    let info = cx.fn_info(value).ok_or_else(|| expects("compile"))?;
                    let compiled = match info.def {
                        Some(def) => cx.jit_compile(def),
                        None => false,
                    };
                    Ok(Value::Bool(compiled))
                },
            )
            .raw_function_sig(
                "eligible",
                RawSig::new()
                    .param("f", TypeDesc::callback(TypeDesc::Unknown))
                    .returns(TypeDesc::of::<bool>()),
                |cx, args| {
                    let value = one_function(args, "eligible")?;
                    let info = cx.fn_info(value).ok_or_else(|| expects("eligible"))?;
                    // Eligibility is exactly "would emit_standalone succeed", so
                    // ask the one source of truth rather than second-guess it.
                    let eligible = match info.def {
                        Some(def) => cx.jit_emit_standalone(def).is_ok(),
                        None => false,
                    };
                    Ok(Value::Bool(eligible))
                },
            )
            .raw_function_sig(
                "code",
                RawSig::new()
                    .param("f", TypeDesc::callback(TypeDesc::Unknown))
                    .returns(TypeDesc::result(TypeDesc::BYTES, TypeDesc::STR)),
                |cx, args| {
                    let value = one_function(args, "code")?;
                    let info = cx.fn_info(value).ok_or_else(|| expects("code"))?;
                    let emitted = standalone(cx, info.def);
                    Ok(result(cx, emitted.map(|code| Value::bytes(code.bytes))))
                },
            )
            .raw_function_sig(
                "signature",
                RawSig::new()
                    .param("f", TypeDesc::callback(TypeDesc::Unknown))
                    .returns(TypeDesc::result(TypeDesc::STR, TypeDesc::STR)),
                |cx, args| {
                    let value = one_function(args, "signature")?;
                    let info = cx.fn_info(value).ok_or_else(|| expects("signature"))?;
                    let emitted = standalone(cx, info.def);
                    Ok(result(cx, emitted.map(|code| Value::str(&code.signature))))
                },
            );
        module.ty::<Verdict>();
    });
}

/// Emits the function behind `def` as standalone code, or `Err` with why —
/// including the case of a value with no body (a closure or native callback).
fn standalone(
    cx: &mut dyn Context,
    def: Option<xur_resolve::DefId>,
) -> Result<xur_runtime::StandaloneCode, String> {
    match def {
        Some(def) => cx.jit_emit_standalone(def),
        None => Err("this value has no body to compile (a closure or native callback)".to_owned()),
    }
}

fn project(verdict: xur_runtime::JitVerdict) -> Verdict {
    Verdict {
        name: verdict.name,
        compilable: verdict.compilable,
        reason: verdict.reason,
    }
}

fn one_function<'a>(args: &'a [Value], who: &str) -> RunResult<&'a Value> {
    match args {
        [value] => Ok(value),
        _ => Err(RuntimeError::new(format!(
            "`jit::{who}` takes one function (f)"
        ))),
    }
}

fn expects(who: &str) -> RuntimeError {
    RuntimeError::new(format!("`jit::{who}` expects a function"))
}
