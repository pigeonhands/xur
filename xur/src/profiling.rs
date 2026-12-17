//! Optional CPU profiling for `xur run`.
//!
//! Built only with the `profiling` feature, and only on Unix: the sampler is
//! driven by Unix signals, so elsewhere the feature builds but does nothing.
//! When that feature is on *and* the
//! `XUR_PROFILE` environment variable names an output path, the VM run is
//! wrapped in a [`pprof`] sampling profiler and a profile is written to that
//! path on exit. With the feature off (the default), [`run`] is a no-op that
//! just calls the closure — so the call site stays unconditional.
//!
//! The output format follows the path's extension:
//!   * `.svg` (or anything else) — an interactive flamegraph.
//!   * `.folded` — collapsed stacks (`root;…;leaf <count>`), one per line, as
//!     inferno / speedscope consume.
//!   * `.json` — a compact summary: total samples, a self-time ranking (each
//!     stack credited to its leaf), and the folded stacks. Easiest to diff and
//!     to read programmatically — pprof itself cannot emit JSON.
//!
//! Profiling uses an in-process `ITIMER_PROF`/`SIGPROF` sampler, which needs no
//! `perf`, no root, and is unaffected by `perf_event_paranoid`. Build with the
//! `profiling` cargo profile so the profile can be symbolicated:
//!
//! ```sh
//! cargo build --profile profiling --features profiling -p xur
//! XUR_PROFILE=flame.svg  target/profiling/xur run script.xur   # flamegraph
//! XUR_PROFILE=prof.json  target/profiling/xur run script.xur   # self-time JSON
//! ```

/// Sampling frequency (Hz); also reported in the JSON output.
#[cfg(all(feature = "profiling", unix))]
const FREQUENCY_HZ: i32 = 1000;

/// Runs `f`, writing a profile to `$XUR_PROFILE` first if profiling is built in
/// and that variable is set. The sampler must live on whichever thread does the
/// work, so call this *inside* the VM's worker thread closure.
#[cfg(all(feature = "profiling", unix))]
pub fn run<T>(f: impl FnOnce() -> T) -> T {
    let Some(path) = std::env::var_os("XUR_PROFILE") else {
        return f();
    };
    let guard = pprof::ProfilerGuardBuilder::default()
        .frequency(FREQUENCY_HZ)
        .blocklist(&["libc", "libgcc", "pthread", "vdso"])
        .build()
        .expect("start the pprof sampler");
    let out = f();
    match guard.report().build() {
        Ok(report) => write_report(&report, std::path::Path::new(&path)),
        Err(error) => eprintln!("profiling: building the report failed: {error}"),
    }
    out
}

/// Passthrough when the profiler isn't built in: the `profiling` feature is
/// off, or the platform isn't Unix (the sampler needs Unix signals). A build
/// with the feature on elsewhere says so rather than ignoring `XUR_PROFILE`.
#[cfg(not(all(feature = "profiling", unix)))]
pub fn run<T>(f: impl FnOnce() -> T) -> T {
    #[cfg(feature = "profiling")]
    if std::env::var_os("XUR_PROFILE").is_some() {
        eprintln!("profiling: not supported on this platform; XUR_PROFILE ignored");
    }
    f()
}

/// Writes `report` to `path` in the format chosen by its extension.
#[cfg(all(feature = "profiling", unix))]
fn write_report(report: &pprof::Report, path: &std::path::Path) {
    let result = match path.extension().and_then(|e| e.to_str()) {
        Some("folded") => write_folded(report, path),
        Some("json") => write_json(report, path),
        _ => write_flamegraph(report, path),
    };
    match result {
        Ok(()) => eprintln!("wrote profile to {}", path.display()),
        Err(error) => eprintln!("profiling: writing {}: {error}", path.display()),
    }
}

/// `root;…;leaf` for one sampled stack, plus its leaf (the innermost frame, for
/// self-time). Mirrors how pprof folds stacks for the flamegraph: outer frames
/// and the inlined symbols within each are both reversed so the root comes
/// first and the executing leaf comes last.
#[cfg(all(feature = "profiling", unix))]
fn folded_line(frames: &pprof::Frames) -> (String, String) {
    let mut parts: Vec<String> = Vec::new();
    for frame in frames.frames.iter().rev() {
        for symbol in frame.iter().rev() {
            parts.push(symbol.name());
        }
    }
    let leaf = parts.last().cloned().unwrap_or_default();
    (leaf, parts.join(";"))
}

#[cfg(all(feature = "profiling", unix))]
fn write_flamegraph(report: &pprof::Report, path: &std::path::Path) -> std::io::Result<()> {
    let file = std::fs::File::create(path)?;
    report
        .flamegraph(file)
        .map_err(|error| std::io::Error::other(error.to_string()))
}

#[cfg(all(feature = "profiling", unix))]
fn write_folded(report: &pprof::Report, path: &std::path::Path) -> std::io::Result<()> {
    use std::io::Write;
    let mut out = std::io::BufWriter::new(std::fs::File::create(path)?);
    for (frames, count) in &report.data {
        let (_, line) = folded_line(frames);
        writeln!(out, "{line} {count}")?;
    }
    out.flush()
}

#[cfg(all(feature = "profiling", unix))]
fn write_json(report: &pprof::Report, path: &std::path::Path) -> std::io::Result<()> {
    use std::io::Write;

    let mut total: i64 = 0;
    let mut self_by: std::collections::HashMap<String, i64> = std::collections::HashMap::new();
    let mut folded: Vec<(String, i64)> = Vec::new();
    for (frames, count) in &report.data {
        let count = *count as i64;
        total += count;
        let (leaf, line) = folded_line(frames);
        *self_by.entry(leaf).or_default() += count;
        folded.push((line, count));
    }
    // Rank functions by self-time (ties broken by name for a stable output).
    let mut ranked: Vec<(String, i64)> = self_by.into_iter().collect();
    ranked.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));

    let mut out = std::io::BufWriter::new(std::fs::File::create(path)?);
    writeln!(out, "{{")?;
    writeln!(out, "  \"total_samples\": {total},")?;
    writeln!(out, "  \"frequency_hz\": {FREQUENCY_HZ},")?;
    writeln!(out, "  \"self_time\": [")?;
    for (i, (name, count)) in ranked.iter().enumerate() {
        let pct = if total > 0 {
            100.0 * *count as f64 / total as f64
        } else {
            0.0
        };
        let comma = if i + 1 < ranked.len() { "," } else { "" };
        writeln!(
            out,
            "    {{\"func\": {}, \"self\": {count}, \"self_pct\": {pct:.2}}}{comma}",
            json_string(name),
        )?;
    }
    writeln!(out, "  ],")?;
    writeln!(out, "  \"folded\": [")?;
    for (i, (line, count)) in folded.iter().enumerate() {
        let comma = if i + 1 < folded.len() { "," } else { "" };
        writeln!(
            out,
            "    {}{comma}",
            json_string(&format!("{line} {count}"))
        )?;
    }
    writeln!(out, "  ]")?;
    writeln!(out, "}}")?;
    out.flush()
}

/// Minimal JSON string literal (quotes + escapes the few characters that need
/// it); symbol names are otherwise plain ASCII.
#[cfg(all(feature = "profiling", unix))]
fn json_string(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 2);
    out.push('"');
    for c in s.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\t' => out.push_str("\\t"),
            '\r' => out.push_str("\\r"),
            c if (c as u32) < 0x20 => out.push_str(&format!("\\u{:04x}", c as u32)),
            c => out.push(c),
        }
    }
    out.push('"');
    out
}
