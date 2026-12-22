//! `std::time` on the web clock. Same API as the native module, except that
//! `sleep` can't block a browser thread and raises instead.

use std::time::Duration as StdDuration;

use facet::Facet;
use web_time::Instant as WebInstant;
use xur::runtime::registry::RawSig;
use xur::runtime::{OneOf, Raise, Registry, RuntimeError, TypeDesc, one_of};

one_of! {
    /// A number of seconds: a whole count or a fractional value.
    enum Secs {
        Int(i64),
        Float(f64),
    }
}

pub fn register(registry: &Registry) {
    registry.lazy_module("std::time", |module| {
        module
            .function("now", || Instant(WebInstant::now()))
            .raw_function_sig(
                "sleep",
                RawSig::new().param(
                    "duration",
                    TypeDesc::union([TypeDesc::Name("i64"), TypeDesc::of::<Duration>()]),
                ),
                |_cx, _args| {
                    Err(RuntimeError::new(
                        "`time::sleep` isn't available in the browser",
                    ))
                },
            )
            .named_function(
                "from_secs",
                &["secs"],
                |secs: OneOf<Secs>| -> Raise<Duration> {
                    Raise(match secs.0 {
                        Secs::Int(n) => u64::try_from(n)
                            .map(|n| Duration(StdDuration::from_secs(n)))
                            .map_err(|_| RuntimeError::new(format!("{n} is not a valid duration"))),
                        Secs::Float(f) => StdDuration::try_from_secs_f64(f)
                            .map(Duration)
                            .map_err(|_| RuntimeError::new(format!("{f} is not a valid duration"))),
                    })
                },
            )
            .named_function("from_millis", &["ms"], |ms: i64| -> Raise<Duration> {
                Raise(
                    u64::try_from(ms)
                        .map(|ms| Duration(StdDuration::from_millis(ms)))
                        .map_err(|_| RuntimeError::new(format!("{ms} is not a valid duration"))),
                )
            });

        module
            .ty::<Instant>()
            .method("elapsed", |i: &Instant| Duration(i.0.elapsed()));

        module
            .ty::<Duration>()
            .method("secs", |d: &Duration| d.0.as_secs() as i64)
            .method("millis", |d: &Duration| d.0.as_millis() as i64)
            .method("micros", |d: &Duration| d.0.as_micros() as i64)
            .method("nanos", |d: &Duration| d.0.as_nanos() as i64)
            .method("as_secs_f64", |d: &Duration| d.0.as_secs_f64());
    });
}

#[derive(Clone, Facet)]
#[facet(opaque)]
struct Instant(WebInstant);

impl std::fmt::Display for Instant {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Instant {{ {:?} }}", self.0)
    }
}

#[derive(Clone, Facet)]
#[facet(opaque)]
struct Duration(StdDuration);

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
