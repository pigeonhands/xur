//! Compiling a program and running one of its functions.

use std::sync::Arc;

use web_time::Instant;
use xur::bytecode::{ItemIndex, fn_signature};
use xur::errors::Level;
use xur::runtime::RuntimeError;
use xur::vm::{Vm, VmOptions};

use crate::vfs::normalize;
use crate::web::{self};
use crate::widget::{self, WIDGET_FN};

use super::Session;
use super::output::{Captured, RunOutput, diagnostics};

/// What [`Session::execute`] calls.
#[derive(Clone, Copy)]
pub(super) enum Call<'a> {
    Main,
    /// The widget function, with the form's values by parameter name.
    Widget(&'a serde_json::Value),
    /// A function by name, with a value for its arguments.
    Function(&'a str, &'a serde_json::Value),
}

/// A call's value as arguments by parameter name: none, the value for one
/// parameter, or an array (in order) or object (by name) for more.
fn by_name(
    params: &[xur::bytecode::ParamSig],
    value: serde_json::Value,
) -> Result<serde_json::Value, String> {
    use serde_json::{Map, Value as Json};
    match (params, value) {
        ([], _) => Ok(Json::Object(Map::new())),
        ([param], value) if !matches!(&value, Json::Object(map) if map.contains_key(&param.name)) => {
            Ok(Json::Object(Map::from_iter([(param.name.clone(), value)])))
        }
        (params, Json::Array(items)) if items.len() == params.len() => Ok(Json::Object(
            params.iter().map(|p| p.name.clone()).zip(items).collect(),
        )),
        (_, value @ Json::Object(_)) => Ok(value),
        (params, _) => Err(format!(
            "it takes {} values: give an array or an object by name",
            params.len()
        )),
    }
}
impl Session {
    /// Compiles the program rooted at `entry` and runs it: its `main`, its
    /// widget function, or another function.
    pub(super) fn execute(&self, entry: &str, call: Call<'_>) -> RunOutput {
        let started = Instant::now();
        let entry = normalize(entry);
        let (render, events) = (&self.render, &self.events);
        // Nothing from an earlier run (one that failed partway, say).
        render.clear();
        events.take();
        self.log_level.reset();
        let registry = Arc::clone(&self.registry);

        let mut out = RunOutput {
            ok: false,
            stdout: String::new(),
            stderr: String::new(),
            html: Vec::new(),
            diagnostics: Vec::new(),
            changes: Vec::new(),
            events: Vec::new(),
            millis: 0.0,
        };

        let loaded = self.load_program(&entry, Arc::clone(&registry));
        let (program, diags) = match loaded {
            Ok(loaded) => loaded,
            Err(error) => {
                out.stderr = format!("couldn't load `{entry}`: {error}\n");
                out.millis = started.elapsed().as_secs_f64() * 1e3;
                return out;
            }
        };

        let failed = diags.iter().any(|d| d.level == Level::Error);
        out.diagnostics = diagnostics(&program.krate.source_map, &diags);
        if failed {
            out.millis = started.elapsed().as_secs_f64() * 1e3;
            return out;
        }

        // What to call: `main`, or a function with the form's (or a link's) values.
        let (function, values) = match call {
            Call::Main => ("main", None),
            Call::Widget(values) => (WIDGET_FN, Some(values.clone())),
            Call::Function(name, value) => (name, Some(value.clone())),
        };
        let args = match values {
            None => Vec::new(),
            Some(values) => {
                let sig = fn_signature(&program, &ItemIndex::new(&program), function);
                let Some(sig) = sig else {
                    out.stderr = format!("`{entry}` has no `{function}` function\n");
                    return out;
                };
                let values = match call {
                    Call::Function(..) => by_name(&sig.params, values),
                    _ => Ok(values),
                };
                match values.and_then(|values| {
                    widget::arguments(&registry, &self.fs, program.resolutions(), &sig, &values)
                }) {
                    Ok(args) => args,
                    Err(error) => {
                        out.stderr = format!("\x1b[31mError:\x1b[0m {error}\n");
                        out.millis = started.elapsed().as_secs_f64() * 1e3;
                        return out;
                    }
                }
            }
        };

        let (stdout, stderr) = (Captured::default(), Captured::default());
        let mut options = VmOptions::default();
        options.stdout = Box::new(stdout.clone());
        options.stderr = Box::new(stderr.clone());
        options.max_call_depth = self.max_call_depth;
        options.instruction_budget = self.instruction_budget;
        let vm = match Vm::with_options(program, registry, options) {
            Ok(vm) => vm,
            Err(error) => {
                out.stderr = format!("\x1b[31mError:\x1b[0m {error}\n");
                out.millis = started.elapsed().as_secs_f64() * 1e3;
                return out;
            }
        };
        let result = vm.call_fn(function, args).unwrap_or_else(|| {
            Err(RuntimeError::new(format!(
                "the program has no `{function}` function"
            )))
        });
        vm.flush_stdout();
        // A widget's (or called function's) node goes after anything it showed.
        let returned = match (&result, call) {
            (Ok(value), Call::Widget(_) | Call::Function(..)) => web::returned_html(value),
            _ => None,
        };

        let program = vm.program();
        let source_map = &program.krate.source_map;
        out.diagnostics
            .extend(diagnostics(source_map, &vm.take_diagnostics()));
        out.stdout = stdout.take();
        out.stderr = stderr.take();
        match result {
            Ok(_) => out.ok = true,
            Err(error) => match error.span() {
                Some(span) => out
                    .diagnostics
                    .extend(diagnostics(source_map, &[error.into_diag(span)])),
                None => {
                    let mut text = format!("\x1b[31mError:\x1b[0m {}\n", error.message());
                    for note in error.notes() {
                        text.push_str(&format!("  {note}\n"));
                    }
                    out.stderr.push_str(&text);
                }
            },
        }
        out.html = render.take();
        out.html.extend(returned);
        out.events = events.take();
        out.changes = self.fs.lock().take_changes();
        out.millis = started.elapsed().as_secs_f64() * 1e3;
        out
    }
}
