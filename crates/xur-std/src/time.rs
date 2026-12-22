use std::time;

use facet::Facet;
use xur_runtime::registry::RawSig;
use xur_runtime::{
    Context, OneOf, Raise, Registry, RunResult, RuntimeError, TypeDesc, Value, one_of,
};

one_of! {
    /// A number of seconds: a whole count or a fractional value.
    enum Secs {
        Int(i64),
        Float(f64),
    }
}

pub(crate) fn register(registry: &Registry) {
    registry.lazy_module("std::time", |module| {
        module
            .function("now", || Instant(time::Instant::now()))
            .raw_function_sig(
                "sleep",
                RawSig::new().param(
                    "duration",
                    TypeDesc::Union(vec![TypeDesc::Name("i64"), TypeDesc::of::<Duration>()]),
                ),
                time_sleep,
            )
            .named_function(
                "from_secs",
                &["secs"],
                |secs: OneOf<Secs>| -> Raise<Duration> {
                    // `from_secs` takes an int or a float — a OneOf union arg.
                    let dur = match secs.0 {
                        Secs::Int(n) => u64::try_from(n)
                            .map(time::Duration::from_secs)
                            .map_err(|_| RuntimeError::new(format!("{n} is not a valid duration"))),
                        // from_secs_f64 panics on these.
                        Secs::Float(f) => time::Duration::try_from_secs_f64(f)
                            .map_err(|_| RuntimeError::new(format!("{f} is not a valid duration"))),
                    };
                    Raise(dur.map(Duration))
                },
            )
            .named_function("from_millis", &["ms"], |ms: i64| -> Raise<Duration> {
                // A negative count would wrap to a huge duration.
                Raise(
                    u64::try_from(ms)
                        .map(|ms| Duration(time::Duration::from_millis(ms)))
                        .map_err(|_| RuntimeError::new(format!("{ms} is not a valid duration"))),
                )
            });

        module
            .ty::<Instant>()
            .method("elapsed", |i: &Instant| Duration(i.0.elapsed()));

        module
            .ty::<Duration>()
            .method("secs", |d: &Duration| {
                count(d.0.as_secs().into(), "seconds")
            })
            .method("millis", |d: &Duration| {
                count(d.0.as_millis(), "milliseconds")
            })
            .method("micros", |d: &Duration| {
                count(d.0.as_micros(), "microseconds")
            })
            .method("nanos", |d: &Duration| count(d.0.as_nanos(), "nanoseconds"))
            .method("as_secs_f64", |d: &Duration| d.0.as_secs_f64());
    });
}

/// A duration's length in `unit` as a script integer.
fn count(amount: u128, unit: &str) -> Raise<i64> {
    Raise(i64::try_from(amount).map_err(|_| {
        RuntimeError::new(format!(
            "the duration is too long to count in {unit}: {amount} does not fit an integer"
        ))
    }))
}

// ── Instant ────────────────────────────────────────────────────────

#[derive(Clone, Facet)]
#[facet(opaque)]
struct Instant(time::Instant);

impl std::fmt::Display for Instant {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Instant {{ {:?} }}", self.0)
    }
}

// ── Duration ───────────────────────────────────────────────────────

#[derive(Clone, Facet)]
#[facet(opaque)]
struct Duration(time::Duration);

impl std::fmt::Display for Duration {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let d = self.0;
        if d.as_secs() > 0 {
            write!(f, "{:.3}s", d.as_secs_f64())
        } else if d.as_millis() > 0 {
            write!(f, "{}ms", d.as_millis())
        } else if d.as_micros() > 0 {
            write!(f, "{}µs", d.as_micros())
        } else {
            write!(f, "{}ns", d.as_nanos())
        }
    }
}

fn time_sleep(_cx: &mut dyn Context, args: &[Value]) -> RunResult<Value> {
    match args {
        [Value::Int(ms)] => {
            std::thread::sleep(time::Duration::from_millis(ms.to_u64().ok_or_else(
                || RuntimeError::new(format!("{ms} is not a valid duration")),
            )?));
        }
        [Value::Native(obj)] => {
            let dur = obj
                .with(|d: &Duration| d.0)
                .ok_or_else(|| RuntimeError::new("`sleep` takes milliseconds or a Duration"))?;
            std::thread::sleep(dur);
        }
        _ => {
            return Err(RuntimeError::new(
                "`sleep` takes milliseconds or a Duration",
            ));
        }
    }
    Ok(Value::Unit)
}
