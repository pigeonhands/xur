//! `std::log` for the browser: messages go to the program's stderr (the
//! page's console pane), filtered by the level set with
//! `log::subscriber().with_max_level(..).init()`. The other builder options
//! are accepted so native scripts run, but have no effect.

use std::sync::Arc;
use std::sync::atomic::{AtomicI64, Ordering};

use facet::Facet;
use xur::runtime::registry::RawSig;
use xur::runtime::{Context, Registry, RunResult, RuntimeError, TypeDesc, Value, XurStr};

const TRACE: i64 = 0;
const DEBUG: i64 = 1;
const INFO: i64 = 2;
const WARN: i64 = 3;
const ERROR: i64 = 4;

/// The level a builder will install; shared with the log functions.
#[derive(Facet, Clone)]
#[facet(opaque)]
struct SubscriberBuilder(i64);

/// The minimum level a session's programs print, which a program sets
/// with `subscriber().init()`.
#[derive(Clone)]
pub struct LogLevel(Arc<AtomicI64>);

impl LogLevel {
    /// Back to the level a program starts with, for the next run.
    pub fn reset(&self) {
        self.0.store(INFO, Ordering::Relaxed);
    }
}

/// Registers `std::log`, returning the level its functions filter by.
pub fn register(registry: &Registry) -> LogLevel {
    let max = Arc::new(AtomicI64::new(INFO));
    let level = LogLevel(Arc::clone(&max));
    registry.lazy_module("std::log", move |module| {
        module.repr_enum(
            "Level",
            &[
                ("Trace", TRACE),
                ("Debug", DEBUG),
                ("Info", INFO),
                ("Warn", WARN),
                ("Error", ERROR),
            ],
        );

        let installed = Arc::clone(&max);
        module
            .ty::<SubscriberBuilder>()
            .raw_method_sig(
                "with_max_level",
                RawSig::new()
                    .param("level", TypeDesc::ANY)
                    .returns(TypeDesc::of::<SubscriberBuilder>()),
                |cx, args| {
                    let level = level_arg(cx, args.get(1))?;
                    xur::runtime::convert::into_value(cx, SubscriberBuilder(level))
                },
            )
            .named_method("with_target", &["_"], |b: &SubscriberBuilder, _: bool| {
                b.clone()
            })
            .named_method("with_file", &["_"], |b: &SubscriberBuilder, _: bool| {
                b.clone()
            })
            .named_method(
                "with_line_number",
                &["_"],
                |b: &SubscriberBuilder, _: bool| b.clone(),
            )
            .named_method("with_ansi", &["_"], |b: &SubscriberBuilder, _: bool| {
                b.clone()
            })
            .method("json", SubscriberBuilder::clone)
            .method("pretty", SubscriberBuilder::clone)
            .method("compact", SubscriberBuilder::clone)
            .named_method("with_filter", &["_"], |b: &SubscriberBuilder, _: XurStr| {
                b.clone()
            })
            .method("truncate", SubscriberBuilder::clone)
            .named_method("to_file", &["_"], |b: &SubscriberBuilder, _: XurStr| {
                b.clone()
            })
            .method("to_stderr", SubscriberBuilder::clone)
            .method("init", move |b: &SubscriberBuilder| {
                installed.store(b.0, Ordering::Relaxed);
            });

        module.function("subscriber", || SubscriberBuilder(INFO));

        for (name, level, tag) in [
            ("trace", TRACE, "\x1b[35mTRACE\x1b[0m"),
            ("debug", DEBUG, "\x1b[34mDEBUG\x1b[0m"),
            ("info", INFO, "\x1b[32m INFO\x1b[0m"),
            ("warn", WARN, "\x1b[33m WARN\x1b[0m"),
            ("error", ERROR, "\x1b[31mERROR\x1b[0m"),
        ] {
            let max = Arc::clone(&max);
            module.raw_function_sig(
                name,
                RawSig::new()
                    .param("message", TypeDesc::STR)
                    .rest("args", TypeDesc::ANY),
                move |cx, args| {
                    if level >= max.load(Ordering::Relaxed) {
                        let message = message(cx, args)?;
                        cx.eprint(&format!("{tag} {message}\n"))?;
                    }
                    Ok(Value::Unit)
                },
            );
        }
    });
    level
}

fn message(cx: &mut dyn Context, args: &[Value]) -> RunResult<String> {
    let Some((Value::Str(template), rest)) = args.split_first() else {
        return Err(RuntimeError::new("log functions take a format string"));
    };
    if rest.is_empty() {
        Ok(template.to_string())
    } else {
        xur::std::fmt::format(cx, template, rest)
    }
}

/// A `Level`, its number, or its name.
fn level_arg(cx: &mut dyn Context, arg: Option<&Value>) -> RunResult<i64> {
    let level = match arg {
        Some(Value::Str(s)) => match &**s {
            "trace" => TRACE,
            "debug" => DEBUG,
            "info" => INFO,
            "warn" => WARN,
            "error" => ERROR,
            other => {
                return Err(RuntimeError::new(format!(
                    "unknown level \"{other}\": expected trace, debug, info, warn, or error"
                )));
            }
        },
        Some(Value::Int(n)) => n.to_i64().unwrap_or(-1),
        Some(Value::Adt(adt)) => cx
            .repr_value(adt.ctor)
            .ok_or_else(|| RuntimeError::new("expected a Level enum value"))?,
        _ => return Err(RuntimeError::new("expected a Level or level string")),
    };
    if (TRACE..=ERROR).contains(&level) {
        Ok(level)
    } else {
        Err(RuntimeError::new(format!("unknown level value {level}")))
    }
}
