//! Running programs and inspecting compiler stages against a session's
//! filesystem. Plain Rust (no wasm-bindgen) so it is tested natively.

use std::io;
use std::path::Path;
use std::sync::Arc;

use xur::bytecode::{ItemIndex, fn_signature};
use xur::errors::{Diag, Level};
use xur::resolve::{LoadOptions, Program};
use xur::runtime::Registry;

use crate::vfs::{SharedFs, normalize};
use crate::web::{EventSink, Events, Render};
use crate::widget::{self, WIDGET_FN};

mod execute;
mod inspect;
mod output;
#[cfg(test)]
mod tests;

use execute::Call;
pub(crate) use output::diagnostics;
pub use output::{Diagnostic, Inspection, RunOutput, WidgetSchema};

pub struct Session {
    fs: SharedFs,
    /// What the current run has shown and emitted; emptied as each run starts.
    render: Render,
    events: Events,
    /// The modules scripts see, built once; a host adds its own through
    /// [`Session::registry`].
    registry: Arc<Registry>,
    /// The level `std::log` filters by, put back before each run.
    log_level: crate::std::LogLevel,
    /// How many instructions a run may execute: see
    /// [`Session::set_instruction_budget`].
    instruction_budget: Option<u64>,
    /// How deeply a run's calls may nest: see
    /// [`Session::set_max_call_depth`].
    max_call_depth: usize,
}

/// How deeply calls may nest by default. Each level uses native stack, and
/// a wasm module's is small and fixed when it is linked: this suits the 16
/// MiB the README builds with, where the VM's own default suits the 64 MiB
/// of a native thread.
pub const DEFAULT_MAX_CALL_DEPTH: usize = 1_000;

impl Default for Session {
    fn default() -> Self {
        // Lets scripts tell where they run (`std::xur::invoked_by()`);
        // only the first call takes effect.
        xur::std::set_invoked_by("web");
        let fs = SharedFs::default();
        let render = Render::default();
        let events = Events::default();
        // The standard library as the browser has it: xur-std without its
        // host-OS modules, plus our replacements and `web`.
        let registry = xur::std::registry();
        let log_level = crate::std::register(&registry, &fs);
        crate::web::register(&registry, &render, &events);
        Self {
            fs,
            render,
            events,
            registry: Arc::new(registry),
            log_level,
            instruction_budget: None,
            max_call_depth: DEFAULT_MAX_CALL_DEPTH,
        }
    }
}

impl Session {
    pub fn fs(&self) -> &SharedFs {
        &self.fs
    }

    /// Calls `sink` with each event a run emits, as it is emitted (they are
    /// also in the run's output).
    pub fn set_event_sink(&mut self, sink: Option<EventSink>) {
        self.events.set_sink(sink);
    }

    /// The modules scripts can use. A host adds its own here (with
    /// `registry.module("name")`); runs after that see them.
    pub fn registry(&self) -> &Registry {
        &self.registry
    }

    /// The registry as the handle programs are loaded with.
    pub(crate) fn shared_registry(&self) -> &Arc<Registry> {
        &self.registry
    }

    /// Limits each run to `budget` bytecode instructions; one that uses
    /// them up stops with an error. `None`, the default, is
    /// no limit.
    ///
    /// A run blocks the thread it is on, so a page has no way to stop a
    /// program that never ends (`while true {}`) except from outside its
    /// worker: a budget is how such a program comes back on its own.
    pub fn set_instruction_budget(&mut self, budget: Option<u64>) {
        self.instruction_budget = budget;
    }

    /// How deeply a run's calls may nest before it stops with an error
    /// instead of overflowing the stack: [`DEFAULT_MAX_CALL_DEPTH`] unless
    /// set. A module linked with a larger or smaller stack than the README
    /// gives it changes this to suit.
    pub fn set_max_call_depth(&mut self, depth: usize) {
        self.max_call_depth = depth;
    }

    /// Loads the program rooted at the file `entry` (normalised) from the
    /// session's filesystem. Its project root, where `use ::name;` looks
    /// for `name.xur`, is the root of the filesystem whichever folder the
    /// entry is in: the files of a session are one project.
    pub(crate) fn load_program(
        &self,
        entry: &str,
        registry: Arc<Registry>,
    ) -> io::Result<(Program, Vec<Diag>)> {
        let options = LoadOptions {
            prelude: Some(xur::std::PRELUDE),
            project_root: Some(Path::new("/")),
            ..LoadOptions::default()
        };
        Program::load_with_options(
            Path::new(entry),
            Box::new(self.fs.clone()),
            Box::new(registry),
            options,
        )
    }

    /// Compiles the program rooted at `entry` and runs its `main`.
    pub fn run(&self, entry: &str) -> RunOutput {
        self.execute(entry, Call::Main)
    }

    /// The form for the widget script at `path`: its `web_widget` function's
    /// parameters, as fields to fill in.
    pub fn widget_schema(&self, path: &str) -> WidgetSchema {
        let path = normalize(path);
        let registry = Arc::clone(&self.registry);
        let loaded = self.load_program(&path, registry);
        let mut schema = WidgetSchema {
            ok: false,
            error: None,
            params: Vec::new(),
            diagnostics: Vec::new(),
        };
        let (program, diags) = match loaded {
            Ok(loaded) => loaded,
            Err(error) => {
                schema.error = Some(format!("couldn't load `{path}`: {error}"));
                return schema;
            }
        };
        schema.diagnostics = diagnostics(&program.krate.source_map, &diags);
        if diags.iter().any(|d| d.level == Level::Error) {
            schema.error = Some("it doesn't compile".to_owned());
            return schema;
        }
        match fn_signature(&program, &ItemIndex::new(&program), WIDGET_FN) {
            Some(sig) => {
                schema.ok = true;
                schema.params = widget::schema(&sig, program.resolutions(), &self.registry);
            }
            None => schema.error = Some(format!("it has no `{WIDGET_FN}` function")),
        }
        schema
    }

    /// Calls the widget script's `web_widget` with `values` (the form's
    /// values, a JSON object by parameter name). The node it returns is the
    /// last item of the output's `html`, after anything it `web::show`ed.
    pub fn call_widget(&self, path: &str, values: &serde_json::Value) -> RunOutput {
        self.execute(path, Call::Widget(values))
    }

    /// Calls the script's function `function` with `value` (JSON) as its
    /// arguments: nothing for none, the value itself for one, an array (one
    /// item each) or an object (by parameter name) for more. What a
    /// `web::action` link runs; a node it returns is shown like a widget's.
    pub fn call(&self, path: &str, function: &str, value: &serde_json::Value) -> RunOutput {
        self.execute(path, Call::Function(function, value))
    }
}
