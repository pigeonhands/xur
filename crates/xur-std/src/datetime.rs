use chrono::{Datelike, Timelike};
use facet::Facet;
use xur_runtime::{OptionalArg, Raise, Registry, RunResult, RuntimeError, XurStr};

/// A recoverable datetime error. Match it as `Err(datetime::Error::Parse)` etc.
#[derive(Clone, Copy, Facet)]
#[repr(C)]
pub enum Error {
    /// `from_timestamp`: the seconds value is out of range.
    InvalidTimestamp,
    /// `parse`: the text is not a datetime in the expected format.
    Parse,
}

impl std::fmt::Display for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Error::InvalidTimestamp => "invalid timestamp",
            Error::Parse => "failed to parse datetime",
        })
    }
}

pub(crate) fn register(registry: &Registry) {
    registry.lazy_module("std::datetime", |module| {
        module.ty::<Error>();
        module
            .function("now", || DateTime(chrono::Local::now().fixed_offset()))
            .function("utc_now", || DateTime(chrono::Utc::now().fixed_offset()))
            .named_function("from_timestamp", &["secs"], |ts: i64| {
                chrono::DateTime::from_timestamp(ts, 0)
                    .map(|dt| DateTime(dt.fixed_offset()))
                    .ok_or(Error::InvalidTimestamp)
            })
            .named_function(
                "parse",
                &["text", "format"],
                |text: XurStr, format: OptionalArg<XurStr>| -> Result<DateTime, Error> {
                    let dt = match format.0 {
                        Some(fmt) => chrono::NaiveDateTime::parse_from_str(&text, &fmt)
                            .map_err(|_| Error::Parse)?
                            .and_utc()
                            .fixed_offset(),
                        None => chrono::DateTime::parse_from_rfc3339(&text)
                            .or_else(|_| chrono::DateTime::parse_from_rfc2822(&text))
                            .map_err(|_| Error::Parse)?,
                    };
                    Ok(DateTime(dt))
                },
            );

        module
            .ty::<DateTime>()
            .method("year", |d: &DateTime| d.0.year() as i64)
            .method("month", |d: &DateTime| d.0.month() as i64)
            .method("day", |d: &DateTime| d.0.day() as i64)
            .method("hour", |d: &DateTime| d.0.hour() as i64)
            .method("minute", |d: &DateTime| d.0.minute() as i64)
            .method("second", |d: &DateTime| d.0.second() as i64)
            .method("timestamp", |d: &DateTime| d.0.timestamp())
            .method("timestamp_millis", |d: &DateTime| d.0.timestamp_millis())
            .method("weekday", |d: &DateTime| d.0.format("%A").to_string())
            .method("iso", |d: &DateTime| d.0.to_rfc3339())
            .named_method(
                "format",
                &["fmt"],
                |d: &DateTime, fmt: XurStr| -> Raise<String> { Raise(format(d, &fmt)) },
            )
            .named_method("add_days", &["n"], |d: &DateTime, n: i64| {
                Raise(add(d, chrono::TimeDelta::try_days(n)))
            })
            .named_method("add_hours", &["n"], |d: &DateTime, n: i64| {
                Raise(add(d, chrono::TimeDelta::try_hours(n)))
            })
            .named_method("add_minutes", &["n"], |d: &DateTime, n: i64| {
                Raise(add(d, chrono::TimeDelta::try_minutes(n)))
            })
            .named_method("add_seconds", &["n"], |d: &DateTime, n: i64| {
                Raise(add(d, chrono::TimeDelta::try_seconds(n)))
            })
            .named_method("add_weeks", &["n"], |d: &DateTime, n: i64| {
                Raise(add(d, chrono::TimeDelta::try_weeks(n)))
            })
            .named_method("add_months", &["n"], |d: &DateTime, n: i64| {
                Raise(add_months(d, Some(n)))
            })
            .named_method("add_years", &["n"], |d: &DateTime, n: i64| {
                Raise(add_months(d, n.checked_mul(12)))
            });
    });
}

#[derive(Clone, Facet)]
#[facet(opaque)]
struct DateTime(chrono::DateTime<chrono::FixedOffset>);

impl std::fmt::Display for DateTime {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}", self.0.to_rfc3339())
    }
}

fn out_of_range() -> RuntimeError {
    RuntimeError::new("datetime: the result is out of range")
}

/// `d` rendered with the strftime-style `template`. An unknown specifier is
/// an error: rendering it would fail part-way through the output.
fn format(d: &DateTime, template: &str) -> RunResult<String> {
    use chrono::format::{Item, StrftimeItems};
    let items: Vec<Item<'_>> = StrftimeItems::new(template).collect();
    if items.contains(&Item::Error) {
        return Err(RuntimeError::new(format!(
            "datetime: invalid format string `{template}`"
        )));
    }
    let mut text = String::new();
    std::fmt::write(
        &mut text,
        format_args!("{}", d.0.format_with_items(items.iter())),
    )
    .map_err(|_| {
        RuntimeError::new(format!(
            "datetime: cannot format this date with `{template}`"
        ))
    })?;
    Ok(text)
}

/// `d + delta`; `delta` is `None` when the count itself was out of range.
fn add(d: &DateTime, delta: Option<chrono::TimeDelta>) -> RunResult<DateTime> {
    delta
        .and_then(|delta| d.0.checked_add_signed(delta))
        .map(DateTime)
        .ok_or_else(out_of_range)
}

/// `d` moved by `months` (negative moves back); `None` when the count
/// overflowed before it got here.
fn add_months(d: &DateTime, months: Option<i64>) -> RunResult<DateTime> {
    let months = months.ok_or_else(out_of_range)?;
    let count = u32::try_from(months.unsigned_abs())
        .map(chrono::Months::new)
        .map_err(|_| out_of_range())?;
    let moved = if months >= 0 {
        d.0.checked_add_months(count)
    } else {
        d.0.checked_sub_months(count)
    };
    moved.map(DateTime).ok_or_else(out_of_range)
}
