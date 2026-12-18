//! `std::log`: tracing-based logging with a builder-style subscriber.
//!
//! ```text
//! use std::log;
//!
//! log::subscriber()
//!     .with_max_level(log::Level::Debug)
//!     .with_target(true)
//!     .with_ansi(true)
//!     .init();
//!
//! log::info("application started");
//! log::debug("value: {}", 42);
//! log::warn("something to watch");
//! ```
//!
//! The JIT's code generator (Cranelift) logs each compiled function's whole IR
//! at INFO, so its targets are held at WARN at any level. A filter that names
//! one turns it back on, e.g. to inspect the code the JIT emits:
//!
//! ```text
//! log::subscriber().with_filter("debug,cranelift_jit=info").init();
//! ```

use std::sync::Arc;

use facet::Facet;
use xur_runtime::registry::RawSig;
use xur_runtime::{
    Context, NativeObject, Registry, RunResult, RuntimeError, TypeDesc, Value, XurStr,
};

use crate::fmt;

/// Output format for the subscriber.
#[derive(Clone, Debug)]
enum Format {
    Full,
    Pretty,
    Compact,
    Json,
}

/// Where log output goes.
#[derive(Clone, Debug)]
enum Output {
    Stderr,
    File(String),
}

/// Configuration carried by the builder.
#[derive(Clone, Debug)]
struct SubscriberConfig {
    max_level: String,
    with_target: bool,
    with_file: bool,
    with_line_number: bool,
    with_ansi: bool,
    truncate: bool,
    format: Format,
    filter: Option<String>,
    output: Output,
}

impl Default for SubscriberConfig {
    fn default() -> Self {
        Self {
            max_level: "info".to_owned(),
            with_target: true,
            with_file: false,
            with_line_number: false,
            with_ansi: true,
            truncate: false,
            format: Format::Full,
            filter: None,
            output: Output::Stderr,
        }
    }
}

/// The builder exposed to xur scripts as a native object.
#[derive(Facet, Clone)]
#[facet(opaque)]
struct SubscriberBuilder(Arc<SubscriberConfig>);

/// Return a new native `SubscriberBuilder` with the same type id as `like`.
fn native(like: &Value, builder: SubscriberBuilder) -> RunResult<Value> {
    let Value::Native(object) = like else {
        return Err(RuntimeError::new("expected a `SubscriberBuilder`"));
    };
    Ok(Value::native(NativeObject::new(object.ty, builder)))
}

fn builder_arg(args: &[Value]) -> RunResult<SubscriberBuilder> {
    match args.first() {
        Some(Value::Native(object)) => object.with(|b: &SubscriberBuilder| b.clone()),
        _ => None,
    }
    .ok_or_else(|| RuntimeError::new("expected a `SubscriberBuilder`"))
}

/// Clone the config, apply a change, return a new builder value.
fn with_config(args: &[Value], change: impl FnOnce(&mut SubscriberConfig)) -> RunResult<Value> {
    let builder = builder_arg(args)?;
    let mut config = SubscriberConfig::clone(&builder.0);
    change(&mut config);
    native(&args[0], SubscriberBuilder(Arc::new(config)))
}

/// Builder-method helper: clone the config, apply `change`, return a new builder.
fn configured(
    b: &SubscriberBuilder,
    change: impl FnOnce(&mut SubscriberConfig),
) -> SubscriberBuilder {
    let mut config = SubscriberConfig::clone(&b.0);
    change(&mut config);
    SubscriberBuilder(Arc::new(config))
}

const LEVEL_TRACE: i64 = 0;
const LEVEL_DEBUG: i64 = 1;
const LEVEL_INFO: i64 = 2;
const LEVEL_WARN: i64 = 3;
const LEVEL_ERROR: i64 = 4;

fn parse_level(s: &str) -> RunResult<tracing::Level> {
    match s {
        "trace" => Ok(tracing::Level::TRACE),
        "debug" => Ok(tracing::Level::DEBUG),
        "info" => Ok(tracing::Level::INFO),
        "warn" => Ok(tracing::Level::WARN),
        "error" => Ok(tracing::Level::ERROR),
        _ => Err(RuntimeError::new(format!(
            "unknown level \"{s}\": expected trace, debug, info, warn, or error"
        ))),
    }
}

fn parse_level_int(v: i64) -> RunResult<&'static str> {
    match v {
        LEVEL_TRACE => Ok("trace"),
        LEVEL_DEBUG => Ok("debug"),
        LEVEL_INFO => Ok("info"),
        LEVEL_WARN => Ok("warn"),
        LEVEL_ERROR => Ok("error"),
        _ => Err(RuntimeError::new(format!("unknown level value {v}"))),
    }
}

fn level_string(cx: &mut dyn Context, args: &[Value], pos: usize) -> RunResult<String> {
    match args.get(pos) {
        Some(Value::Str(s)) => {
            parse_level(s)?;
            Ok(s.to_string())
        }
        Some(Value::Int(v)) => {
            let n = v
                .to_i64()
                .ok_or_else(|| RuntimeError::new("level out of range"))?;
            Ok(parse_level_int(n)?.to_string())
        }
        Some(Value::Adt(adt)) => {
            let v = cx
                .repr_value(adt.ctor)
                .ok_or_else(|| RuntimeError::new("expected a Level enum value"))?;
            Ok(parse_level_int(v)?.to_string())
        }
        _ => Err(RuntimeError::new("expected a Level or level string")),
    }
}

/// Install the subscriber described by `config`.
fn init_subscriber(config: &SubscriberConfig) -> RunResult<()> {
    // EnvFilter returns Interest::sometimes() for all callsites, forcing
    // the tracing dispatcher to re-check enabled() per event.  Under
    // hook-heavy workloads (function detours, coreclr init, open/openat
    // interception) the callsite Interest cache can go stale and silently
    // drop events.  When the user only needs a simple max-level gate, we
    // skip EnvFilter entirely and use the fmt subscriber's built-in
    // with_max_level(), which yields Interest::always() — callsites below
    // the level are permanently enabled and never re-checked.
    if config.filter.is_some() || std::env::var_os("RUST_LOG").is_some() {
        return init_subscriber_envfilter(config);
    }

    use tracing_subscriber::prelude::*;

    let level = parse_level(&config.max_level).unwrap_or(tracing::Level::INFO);

    macro_rules! apply_common {
        ($layer:expr, $config:expr) => {
            $layer
                .with_target($config.with_target)
                .with_file($config.with_file)
                .with_line_number($config.with_line_number)
                .with_ansi($config.with_ansi)
        };
    }

    match &config.output {
        Output::Stderr => match config.format {
            Format::Full => {
                apply_common!(tracing_subscriber::fmt(), config)
                    .with_max_level(level)
                    .finish()
                    .with(quiet_dependency_targets(level))
                    .try_init()
                    .map_err(|e| RuntimeError::new(format!("log init failed: {e}")))?;
            }
            Format::Pretty => {
                apply_common!(tracing_subscriber::fmt().pretty(), config)
                    .with_max_level(level)
                    .finish()
                    .with(quiet_dependency_targets(level))
                    .try_init()
                    .map_err(|e| RuntimeError::new(format!("log init failed: {e}")))?;
            }
            Format::Compact => {
                apply_common!(tracing_subscriber::fmt().compact(), config)
                    .with_max_level(level)
                    .finish()
                    .with(quiet_dependency_targets(level))
                    .try_init()
                    .map_err(|e| RuntimeError::new(format!("log init failed: {e}")))?;
            }
            Format::Json => {
                tracing_subscriber::fmt()
                    .json()
                    .with_target(config.with_target)
                    .with_file(config.with_file)
                    .with_line_number(config.with_line_number)
                    .with_ansi(config.with_ansi)
                    .with_max_level(level)
                    .finish()
                    .with(quiet_dependency_targets(level))
                    .try_init()
                    .map_err(|e| RuntimeError::new(format!("log init failed: {e}")))?;
            }
        },
        Output::File(path) => {
            if config.truncate {
                let _ = std::fs::write(path, b"");
            }
            let file = std::fs::OpenOptions::new()
                .create(true)
                .append(true)
                .open(path)
                .map_err(|e| RuntimeError::new(format!("log init: {e}")))?;
            let writer = std::sync::Mutex::new(file);
            match config.format {
                Format::Full => {
                    tracing_subscriber::fmt()
                        .with_writer(writer)
                        .with_target(config.with_target)
                        .with_file(config.with_file)
                        .with_line_number(config.with_line_number)
                        .with_ansi(false)
                        .with_max_level(level)
                        .finish()
                        .with(quiet_dependency_targets(level))
                        .try_init()
                        .map_err(|e| RuntimeError::new(format!("log init failed: {e}")))?;
                }
                Format::Pretty => {
                    tracing_subscriber::fmt()
                        .pretty()
                        .with_writer(writer)
                        .with_target(config.with_target)
                        .with_file(config.with_file)
                        .with_line_number(config.with_line_number)
                        .with_ansi(false)
                        .with_max_level(level)
                        .finish()
                        .with(quiet_dependency_targets(level))
                        .try_init()
                        .map_err(|e| RuntimeError::new(format!("log init failed: {e}")))?;
                }
                Format::Compact => {
                    tracing_subscriber::fmt()
                        .compact()
                        .with_writer(writer)
                        .with_target(config.with_target)
                        .with_file(config.with_file)
                        .with_line_number(config.with_line_number)
                        .with_ansi(false)
                        .with_max_level(level)
                        .finish()
                        .with(quiet_dependency_targets(level))
                        .try_init()
                        .map_err(|e| RuntimeError::new(format!("log init failed: {e}")))?;
                }
                Format::Json => {
                    tracing_subscriber::fmt()
                        .json()
                        .with_writer(writer)
                        .with_target(config.with_target)
                        .with_file(config.with_file)
                        .with_line_number(config.with_line_number)
                        .with_ansi(false)
                        .with_max_level(level)
                        .finish()
                        .with(quiet_dependency_targets(level))
                        .try_init()
                        .map_err(|e| RuntimeError::new(format!("log init failed: {e}")))?;
                }
            }
        }
    }

    // Callsites registered before the subscriber was set get stale Interest
    // values (usually Interest::never). Rebuild the cache so every existing
    // callsite re-evaluates against the new subscriber — this makes tracing
    // work from threads that emitted callsites before this point (hook
    // threads, spawned init threads, etc.).
    tracing::callsite::rebuild_interest_cache();

    Ok(())
}

/// Dependencies whose own logging is noise in a script's log: Cranelift
/// prints every JIT-compiled function's whole IR at INFO. They are held at
/// WARN unless a filter names them (`.with_filter("cranelift_jit=info")`).
const QUIET_DEPENDENCY_TARGETS: &[&str] = &[
    "cranelift_codegen",
    "cranelift_frontend",
    "cranelift_jit",
    "cranelift_module",
    "regalloc2",
];

/// A static filter passing everything at `level` except the
/// [`QUIET_DEPENDENCY_TARGETS`], which pass at WARN (or `level`, if stricter).
/// Static, so callsite interest stays cached (see `init_subscriber`).
fn quiet_dependency_targets(level: tracing::Level) -> tracing_subscriber::filter::Targets {
    let quiet_level = level.min(tracing::Level::WARN);
    tracing_subscriber::filter::Targets::new()
        .with_default(level)
        .with_targets(
            QUIET_DEPENDENCY_TARGETS
                .iter()
                .map(|&target| (target, quiet_level)),
        )
}

/// Adds a `target=warn` directive for each [`QUIET_DEPENDENCY_TARGETS`] entry
/// that neither the script's filter nor `RUST_LOG` mentions.
fn quiet_dependency_directives(
    mut env_filter: tracing_subscriber::EnvFilter,
    script_filter: Option<&str>,
) -> tracing_subscriber::EnvFilter {
    let rust_log = std::env::var("RUST_LOG").unwrap_or_default();
    for &target in QUIET_DEPENDENCY_TARGETS {
        let named = |filter: &str| filter.contains(target);
        if named(&rust_log) || script_filter.is_some_and(named) {
            continue;
        }
        if let Ok(directive) = format!("{target}=warn").parse() {
            env_filter = env_filter.add_directive(directive);
        }
    }
    env_filter
}

/// EnvFilter path — used only when RUST_LOG or a custom filter is set.
fn init_subscriber_envfilter(config: &SubscriberConfig) -> RunResult<()> {
    use tracing_subscriber::prelude::*;

    let env_filter = match &config.filter {
        Some(filter) => {
            tracing_subscriber::EnvFilter::try_from_default_env().unwrap_or_else(|_| {
                filter
                    .parse()
                    .unwrap_or_else(|_| config.max_level.clone().into())
            })
        }
        None => tracing_subscriber::EnvFilter::try_from_default_env()
            .unwrap_or_else(|_| config.max_level.clone().into()),
    };
    let env_filter = quiet_dependency_directives(env_filter, config.filter.as_deref());

    macro_rules! apply_common {
        ($layer:expr, $config:expr) => {
            $layer
                .with_target($config.with_target)
                .with_file($config.with_file)
                .with_line_number($config.with_line_number)
                .with_ansi($config.with_ansi)
        };
    }

    match &config.output {
        Output::Stderr => match config.format {
            Format::Full => {
                let layer = apply_common!(tracing_subscriber::fmt::layer(), config);
                tracing_subscriber::registry()
                    .with(env_filter)
                    .with(layer)
                    .try_init()
                    .map_err(|e| RuntimeError::new(format!("log init failed: {e}")))?;
            }
            Format::Pretty => {
                let layer = apply_common!(tracing_subscriber::fmt::layer().pretty(), config);
                tracing_subscriber::registry()
                    .with(env_filter)
                    .with(layer)
                    .try_init()
                    .map_err(|e| RuntimeError::new(format!("log init failed: {e}")))?;
            }
            Format::Compact => {
                let layer = apply_common!(tracing_subscriber::fmt::layer().compact(), config);
                tracing_subscriber::registry()
                    .with(env_filter)
                    .with(layer)
                    .try_init()
                    .map_err(|e| RuntimeError::new(format!("log init failed: {e}")))?;
            }
            Format::Json => {
                let layer = tracing_subscriber::fmt::layer()
                    .json()
                    .with_target(config.with_target)
                    .with_file(config.with_file)
                    .with_line_number(config.with_line_number)
                    .with_ansi(config.with_ansi);
                tracing_subscriber::registry()
                    .with(env_filter)
                    .with(layer)
                    .try_init()
                    .map_err(|e| RuntimeError::new(format!("log init failed: {e}")))?;
            }
        },
        Output::File(path) => {
            if config.truncate {
                let _ = std::fs::write(path, b"");
            }
            let file = std::fs::OpenOptions::new()
                .create(true)
                .append(true)
                .open(path)
                .map_err(|e| RuntimeError::new(format!("log init: {e}")))?;
            let writer = std::sync::Mutex::new(file);
            match config.format {
                Format::Full => {
                    let layer = tracing_subscriber::fmt::layer()
                        .with_writer(writer)
                        .with_target(config.with_target)
                        .with_file(config.with_file)
                        .with_line_number(config.with_line_number)
                        .with_ansi(false);
                    tracing_subscriber::registry()
                        .with(env_filter)
                        .with(layer)
                        .try_init()
                        .map_err(|e| RuntimeError::new(format!("log init failed: {e}")))?;
                }
                Format::Pretty => {
                    let layer = tracing_subscriber::fmt::layer()
                        .pretty()
                        .with_writer(writer)
                        .with_target(config.with_target)
                        .with_file(config.with_file)
                        .with_line_number(config.with_line_number)
                        .with_ansi(false);
                    tracing_subscriber::registry()
                        .with(env_filter)
                        .with(layer)
                        .try_init()
                        .map_err(|e| RuntimeError::new(format!("log init failed: {e}")))?;
                }
                Format::Compact => {
                    let layer = tracing_subscriber::fmt::layer()
                        .compact()
                        .with_writer(writer)
                        .with_target(config.with_target)
                        .with_file(config.with_file)
                        .with_line_number(config.with_line_number)
                        .with_ansi(false);
                    tracing_subscriber::registry()
                        .with(env_filter)
                        .with(layer)
                        .try_init()
                        .map_err(|e| RuntimeError::new(format!("log init failed: {e}")))?;
                }
                Format::Json => {
                    let layer = tracing_subscriber::fmt::layer()
                        .json()
                        .with_writer(writer)
                        .with_target(config.with_target)
                        .with_file(config.with_file)
                        .with_line_number(config.with_line_number)
                        .with_ansi(false);
                    tracing_subscriber::registry()
                        .with(env_filter)
                        .with(layer)
                        .try_init()
                        .map_err(|e| RuntimeError::new(format!("log init failed: {e}")))?;
                }
            }
        }
    }

    tracing::callsite::rebuild_interest_cache();

    Ok(())
}

pub(crate) fn register(registry: &Registry) {
    registry.lazy_module("std::log", |module| {
        // subscriber() — returns a new SubscriberBuilder with defaults.
        let level = module.repr_enum_type(
            "Level",
            &[
                ("Trace", LEVEL_TRACE),
                ("Debug", LEVEL_DEBUG),
                ("Info", LEVEL_INFO),
                ("Warn", LEVEL_WARN),
                ("Error", LEVEL_ERROR),
            ],
        );

        module
            .ty::<SubscriberBuilder>()
            .raw_method_sig(
                "with_max_level",
                RawSig::new()
                    .param(
                        "level",
                        TypeDesc::union([TypeDesc::Native(level), TypeDesc::STR]),
                    )
                    .returns(TypeDesc::of::<SubscriberBuilder>()),
                |cx, args| {
                    let level = level_string(cx, args, 1)?;
                    with_config(args, |c| c.max_level = level)
                },
            )
            .named_method("with_target", &["v"], |b: &SubscriberBuilder, v: bool| {
                configured(b, |c| c.with_target = v)
            })
            .named_method("with_file", &["v"], |b: &SubscriberBuilder, v: bool| {
                configured(b, |c| c.with_file = v)
            })
            .named_method(
                "with_line_number",
                &["v"],
                |b: &SubscriberBuilder, v: bool| configured(b, |c| c.with_line_number = v),
            )
            .named_method("with_ansi", &["v"], |b: &SubscriberBuilder, v: bool| {
                configured(b, |c| c.with_ansi = v)
            })
            .method("json", |b: &SubscriberBuilder| {
                configured(b, |c| c.format = Format::Json)
            })
            .method("pretty", |b: &SubscriberBuilder| {
                configured(b, |c| c.format = Format::Pretty)
            })
            .method("compact", |b: &SubscriberBuilder| {
                configured(b, |c| c.format = Format::Compact)
            })
            .named_method(
                "with_filter",
                &["filter"],
                |b: &SubscriberBuilder, filter: XurStr| {
                    configured(b, |c| c.filter = Some(filter.to_string()))
                },
            )
            .method("truncate", |b: &SubscriberBuilder| {
                configured(b, |c| c.truncate = true)
            })
            .named_method(
                "to_file",
                &["path"],
                |b: &SubscriberBuilder, path: XurStr| {
                    configured(b, |c| c.output = Output::File(path.to_string()))
                },
            )
            .method("to_stderr", |b: &SubscriberBuilder| {
                configured(b, |c| c.output = Output::Stderr)
            })
            .raw_method_sig("init", RawSig::new(), |_cx, args| {
                let builder = builder_arg(args)?;
                init_subscriber(&builder.0)?;
                Ok(Value::Unit)
            });

        // subscriber() — module-level function returning a fresh builder.
        module.function("subscriber", || {
            SubscriberBuilder(Arc::new(SubscriberConfig::default()))
        });

        // Log functions: trace, debug, info, warn, error.
        let message = || {
            RawSig::new()
                .param("format", TypeDesc::STR)
                .rest("args", TypeDesc::ANY)
        };
        module.raw_function_sig("trace", message(), |cx, args| {
            let msg = log_message(cx, args)?;
            tracing::trace!("{}", msg);
            Ok(Value::Unit)
        });
        module.raw_function_sig("debug", message(), |cx, args| {
            let msg = log_message(cx, args)?;
            tracing::debug!("{}", msg);
            Ok(Value::Unit)
        });
        module.raw_function_sig("info", message(), |cx, args| {
            let msg = log_message(cx, args)?;
            tracing::info!("{}", msg);
            Ok(Value::Unit)
        });
        module.raw_function_sig("warn", message(), |cx, args| {
            let msg = log_message(cx, args)?;
            tracing::warn!("{}", msg);
            Ok(Value::Unit)
        });
        module.raw_function_sig("error", message(), |cx, args| {
            let msg = log_message(cx, args)?;
            tracing::error!("{}", msg);
            Ok(Value::Unit)
        });
    });
}

/// Format a log message from args: `(template, args...)`.
fn log_message(cx: &mut dyn Context, args: &[Value]) -> RunResult<String> {
    let Some((Value::Str(template), rest)) = args.split_first() else {
        return Err(RuntimeError::new("log functions take a format string"));
    };
    if rest.is_empty() {
        Ok(template.to_string())
    } else {
        fmt::format(cx, template, rest)
    }
}

#[cfg(test)]
mod tests {
    use tracing::Level;

    use super::*;

    #[test]
    fn cranelift_is_held_at_warn_by_default() {
        let targets = quiet_dependency_targets(Level::DEBUG);
        assert!(!targets.would_enable("cranelift_jit::backend", &Level::INFO));
        assert!(targets.would_enable("cranelift_jit::backend", &Level::WARN));
        // Everything else still passes at the script's level.
        assert!(targets.would_enable("xur_stub", &Level::DEBUG));
    }

    #[test]
    fn a_stricter_level_also_applies_to_cranelift() {
        let targets = quiet_dependency_targets(Level::ERROR);
        assert!(!targets.would_enable("cranelift_jit", &Level::WARN));
        assert!(targets.would_enable("cranelift_jit", &Level::ERROR));
    }

    #[test]
    fn a_filter_naming_cranelift_keeps_its_level() {
        let base: tracing_subscriber::EnvFilter = "info,cranelift_jit=info".parse().unwrap();
        let filter = quiet_dependency_directives(base, Some("info,cranelift_jit=info"));
        let shown = filter.to_string();
        assert!(!shown.contains("cranelift_jit=warn"), "{shown}");
        assert!(shown.contains("cranelift_codegen=warn"), "{shown}");
    }
}
