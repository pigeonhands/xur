//! Running programs and inspecting compiler stages against a session's
//! filesystem. Plain Rust (no wasm-bindgen) so it is tested natively.

use std::io::{self, Write};
use std::path::Path;
use std::sync::{Arc, Mutex, PoisonError};

use serde::Serialize;
use web_time::Instant;
use xur::ast::NodeIdGen;
use xur::bytecode::{ItemIndex, ItemRef, fn_signature};
use xur::errors::{Diag, Emitter, Level};
use xur::parser::Lexer;
use xur::resolve::{LoadOptions, Program};
use xur::runtime::{Registry, RuntimeError};
use xur::span::{SourceMap, Span};
use xur::vm::{Vm, VmOptions};

use crate::vfs::{Change, SharedFs, normalize};
use crate::web::{self, Event, EventSink, Events, Render};
use crate::widget::{self, Field, WIDGET_FN};

/// A diagnostic, rendered for the console and located for the editor.
#[derive(Clone, Debug, Serialize)]
pub struct Diagnostic {
    /// `"error"` or `"warning"`.
    pub level: String,
    pub message: String,
    /// ariadne's report, with ANSI colours.
    pub rendered: String,
    /// The file the primary span is in, if it has one.
    pub file: Option<String>,
    /// UTF-16 offsets into that file, as editors count.
    pub from: usize,
    pub to: usize,
}

#[derive(Clone, Debug, Serialize)]
pub struct RunOutput {
    /// Whether the program compiled and `main` returned without error.
    pub ok: bool,
    pub stdout: String,
    pub stderr: String,
    /// What the program rendered with `web::show`, in order.
    pub html: Vec<String>,
    pub diagnostics: Vec<Diagnostic>,
    /// Files the program wrote or removed.
    pub changes: Vec<Change>,
    /// What the program sent with `web::emit`, in order.
    pub events: Vec<Event>,
    pub millis: f64,
}

impl RunOutput {
    /// The output of a call that was not made, because of `error`.
    pub fn refused(error: &str) -> Self {
        Self {
            ok: false,
            stdout: String::new(),
            stderr: format!("\x1b[31mError:\x1b[0m {error}\n"),
            html: Vec::new(),
            diagnostics: Vec::new(),
            changes: Vec::new(),
            events: Vec::new(),
            millis: 0.0,
        }
    }
}

/// The form for a widget script, from [`Session::widget_schema`].
#[derive(Clone, Debug, Serialize)]
pub struct WidgetSchema {
    /// Whether it compiled and has a `web_widget` function.
    pub ok: bool,
    /// Why not, if not.
    pub error: Option<String>,
    /// One field per parameter of `web_widget`.
    pub params: Vec<Field>,
    pub diagnostics: Vec<Diagnostic>,
}

#[derive(Clone, Debug, Serialize)]
pub struct Inspection {
    pub text: String,
    pub diagnostics: Vec<Diagnostic>,
}

/// A growable buffer the VM writes into, readable afterwards.
#[derive(Clone, Default)]
struct Captured(Arc<Mutex<Vec<u8>>>);

impl Captured {
    fn take(&self) -> String {
        let bytes = std::mem::take(&mut *self.0.lock().unwrap_or_else(PoisonError::into_inner));
        String::from_utf8_lossy(&bytes).into_owned()
    }
}

impl Write for Captured {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        self.0
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .extend_from_slice(buf);
        Ok(buf.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

/// What [`Session::execute`] calls.
#[derive(Clone, Copy)]
enum Call<'a> {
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

    /// Compiles the program rooted at `entry` and runs it: its `main`, its
    /// widget function, or another function.
    fn execute(&self, entry: &str, call: Call<'_>) -> RunOutput {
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

    /// One row per token: position, kind, and the text it covers.
    pub fn tokens(&self, path: &str) -> Inspection {
        self.with_file(path, |source_map, file| {
            let (tokens, errors) = Lexer::for_file(file).tokenise();
            let mut text = String::new();
            for token in &tokens {
                let position = file.line_col(token.span.start).to_string();
                let kind = token.kind.to_string();
                text.push_str(&format!(
                    "{position:<8} {kind:<10} {}\n",
                    file.slice(token.span)
                ));
            }
            let diags: Vec<Diag> = errors.into_iter().map(Diag::from).collect();
            Inspection {
                text,
                diagnostics: diagnostics(source_map, &diags),
            }
        })
    }

    /// The module's syntax tree, with `Err` nodes where parsing failed.
    pub fn ast(&self, path: &str) -> Inspection {
        self.with_file(path, |source_map, file| {
            let (module, diags) = xur::parser::parse_file(file, &mut NodeIdGen::default());
            Inspection {
                text: format!("{module:#?}\n"),
                diagnostics: diagnostics(source_map, &diags),
            }
        })
    }

    /// The bytecode of every function and constant in the root module.
    pub fn bytecode(&self, entry: &str) -> Inspection {
        let entry = normalize(entry);
        let registry = Arc::clone(&self.registry);
        let loaded = self.load_program(&entry, registry);
        let (program, diags) = match loaded {
            Ok(loaded) => loaded,
            Err(error) => return failed_inspection(&entry, &error),
        };
        let diagnostics = diagnostics(&program.krate.source_map, &diags);
        if diags.iter().any(|d| d.level == Level::Error) {
            return Inspection {
                text: String::new(),
                diagnostics,
            };
        }

        let items = ItemIndex::new(&program);
        let root = program.krate.root;
        let mut defs: Vec<_> = items
            .iter()
            .filter_map(|(def, item)| match item {
                ItemRef::Fn { item, module, .. } if module == root => Some((item.body.span, def)),
                ItemRef::Const { item, module } if module == root => Some((item.expr.span, def)),
                _ => None,
            })
            .collect();
        defs.sort_by_key(|(span, _)| span.start);
        let mut text = String::new();
        for (_, def) in defs {
            if let Some((mut function, _)) = xur::bytecode::lower(&program, &items, def) {
                // The code as the VM runs it.
                xur::bytecode::fold_copies(&mut function);
                text.push_str(&format!(
                    "{}\n",
                    xur::bytecode::display_function(&function, program.resolutions())
                ));
            }
        }
        Inspection { text, diagnostics }
    }

    fn with_file(
        &self,
        path: &str,
        f: impl FnOnce(&SourceMap, &xur::span::SourceFile) -> Inspection,
    ) -> Inspection {
        let path = normalize(path);
        let src = match self.fs.lock().read_to_string(&path) {
            Ok(src) => src,
            Err(error) => return failed_inspection(&path, &error),
        };
        let mut source_map = SourceMap::new();
        let file = source_map.add_file(path, src);
        f(&source_map, &file)
    }
}

fn failed_inspection(path: &str, error: &io::Error) -> Inspection {
    Inspection {
        text: format!("couldn't load `{path}`: {error}\n"),
        diagnostics: Vec::new(),
    }
}

pub(crate) fn diagnostics(source_map: &SourceMap, diags: &[Diag]) -> Vec<Diagnostic> {
    let emitter = Emitter::new(source_map).with_color(true);
    diags
        .iter()
        .map(|diag| {
            let mut rendered = Vec::new();
            // Writing to a Vec can't fail; a rendering bug shouldn't hide the message.
            if emitter.emit(diag, &mut rendered).is_err() || rendered.is_empty() {
                rendered = format!("{}: {}\n", diag.level, diag.message).into_bytes();
            }
            let (file, from, to) = locate(source_map, diag.span);
            Diagnostic {
                level: diag.level.to_string(),
                message: diag.message.clone(),
                rendered: String::from_utf8_lossy(&rendered).into_owned(),
                file,
                from,
                to,
            }
        })
        .collect()
}

/// The file `span` is in and its UTF-16 offsets within it. The prelude and
/// spans that point nowhere come back without a file.
fn locate(source_map: &SourceMap, span: Span) -> (Option<String>, usize, usize) {
    if source_map.files().is_empty() || (span.start == 0 && span.end == 0) {
        return (None, 0, 0);
    }
    let file = source_map.lookup_file(span.start);
    if !file.contains(span.start) && span.start != file.end() {
        return (None, 0, 0);
    }
    let utf16 = |pos: usize| {
        let local = pos.saturating_sub(file.start).min(file.src.len());
        let local = (0..=local)
            .rev()
            .find(|&i| file.src.is_char_boundary(i))
            .unwrap_or(0);
        file.src[..local].encode_utf16().count()
    };
    let end = span.end.clamp(span.start, file.end());
    (Some(file.name.clone()), utf16(span.start), utf16(end))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn session(files: &[(&str, &str)]) -> Session {
        let session = Session::default();
        for (path, src) in files {
            session.fs().lock().put(path, src.as_bytes().to_vec());
        }
        session
    }

    #[test]
    fn writing_into_a_missing_folder_names_it() {
        let s = session(&[(
            "/main.xur",
            r#"
            use std::{fs, io};
            fn main() {
                match fs::write_bytes("/out/deep/x.bin", std::bytes::from_list([1])) {
                    Err(io::Error::DirectoryDoesNotExist(dir)) => io::println("missing {}", dir),
                    Err(e) => io::println("other {}", e),
                    Ok(_) => io::println("wrote"),
                }
                fs::create_dir_all("/out/deep").unwrap();
                fs::write_bytes("/out/deep/x.bin", std::bytes::from_list([1])).unwrap();
                io::println("then {}", fs::exists("/out/deep/x.bin"));
            }
            "#,
        )]);
        let out = s.run("/main.xur");
        assert!(out.ok, "{}", out.stderr);
        assert_eq!(out.stdout, "missing /out/deep\nthen true\n");
    }

    #[test]
    fn a_widget_file_can_start_as_the_file_being_viewed() {
        let s = session(&[(
            "/widget/pick.xur",
            r#"
            struct Pick {
                #[current]
                viewed: web::File,
                other: web::File,
            }
            fn web_widget(pick: Pick) -> web::Node { web::text(pick.viewed.name()) }
            "#,
        )]);
        let schema = serde_json::to_value(s.widget_schema("/widget/pick.xur")).unwrap();
        let fields = &schema["params"][0]["input"]["fields"];
        assert_eq!(
            fields[0]["input"],
            serde_json::json!({ "kind": "file", "current": true }),
            "{schema}"
        );
        assert_eq!(
            fields[1]["input"],
            serde_json::json!({ "kind": "file" }),
            "{schema}"
        );
    }

    #[test]
    fn a_widget_file_comes_by_path_or_as_base64() {
        let s = session(&[(
            "/widget/size.xur",
            r#"
            fn web_widget(file: web::File) -> web::Node {
                web::text(std::fmt::format("{} {}", file.name(), file.get().len()))
            }
            "#,
        )]);
        s.fs().lock().put("/data/blob.bin", vec![1, 2, 3, 4, 5]);
        let by_path = s.call_widget(
            "/widget/size.xur",
            &serde_json::json!({ "file": { "name": "blob.bin", "path": "/data/blob.bin" } }),
        );
        assert!(by_path.ok, "{}", by_path.stderr);
        assert_eq!(
            by_path.html,
            ["<span class=\"xw-text\">blob.bin 5</span>".to_owned()]
        );
        let uploaded = s.call_widget(
            "/widget/size.xur",
            &serde_json::json!({ "file": { "name": "up.bin", "base64": "AQID" } }),
        );
        assert!(uploaded.ok, "{}", uploaded.stderr);
        assert_eq!(
            uploaded.html,
            ["<span class=\"xw-text\">up.bin 3</span>".to_owned()]
        );
        let missing = s.call_widget(
            "/widget/size.xur",
            &serde_json::json!({ "file": { "name": "gone", "path": "/gone.bin" } }),
        );
        assert!(
            !missing.ok && missing.stderr.contains("/gone.bin"),
            "{}",
            missing.stderr
        );
    }

    #[test]
    fn calls_a_function_by_name_with_a_value() {
        let s = session(&[(
            "/w.xur",
            r#"
            fn none() { std::io::println("none"); }
            fn one(offset: i64) -> web::Node { web::text(offset + 1) }
            fn two(a: str, b: i64) { std::io::println("{} {}", a, b); }
            "#,
        )]);
        assert_eq!(
            s.call("/w.xur", "none", &serde_json::Value::Null).stdout,
            "none\n"
        );
        let one = s.call("/w.xur", "one", &serde_json::json!(41));
        assert!(one.ok, "{}", one.stderr);
        assert_eq!(one.html, ["<span class=\"xw-text\">42</span>".to_owned()]);
        assert_eq!(
            s.call("/w.xur", "two", &serde_json::json!(["x", 2])).stdout,
            "x 2\n"
        );
        assert_eq!(
            s.call("/w.xur", "two", &serde_json::json!({ "b": 3, "a": "y" }))
                .stdout,
            "y 3\n"
        );
        let missing = s.call("/w.xur", "nope", &serde_json::Value::Null);
        assert!(!missing.ok && missing.stderr.contains("no `nope` function"));
    }

    #[test]
    fn scripts_and_hosts_share_a_dotnet_module() {
        use std::sync::{Arc, Mutex};
        use xur::std::re::dotnet::DotnetModule;

        let shared = Arc::new(Mutex::new(hao::Module::new(
            "Host",
            hao::prelude::ModuleKind::Dll,
            hao::prelude::TargetRuntime::NetCore(9),
        )));
        let s = session(&[(
            "/main.xur",
            r#"
            use std::re::dotnet;
            fn main() {
                let m = host::module();
                m.add_type(dotnet::static_class(m, "App", "Added"));
            }"#,
        )]);
        let handle = DotnetModule::from_shared(Arc::clone(&shared));
        s.registry()
            .module("host")
            .function("module", move || handle.clone());
        let out = s.run("/main.xur");
        assert!(out.ok, "{}{:?}", out.stderr, out.diagnostics);
        // The script's edit is in the host's module.
        let module = shared.lock().unwrap();
        assert!(
            module
                .all_types()
                .iter()
                .any(|t| t.get().full_name() == "App.Added")
        );
    }

    #[test]
    fn scripts_read_and_edit_method_bodies() {
        let s = session(&[(
            "/main.xur",
            r#"
            use std::io;
            use std::re::dotnet;
            use std::re::dotnet::{ConsoleMethod, WellKnownModule};

            fn main() -> Result<()> {
                let sig = dotnet::sig;
                let m = dotnet::new("Edit");
                m.add_assembly_ref(WellKnownModule::SystemConsole);
                let write_line = m.import_well_known_method(ConsoleMethod::WriteLineStr)?;
                let e = dotnet::il::emitter();
                e.ldstr("hi");
                e.call(write_line);
                e.ret();
                let main = dotnet::public_static_method("Main", sig::method_static(sig::void(), []), e.finish());
                let program = dotnet::static_class(m, "App", "Program");
                let entry = program.add_method(main);
                m.add_type(program);

                io::println("{}", dotnet::method_name(ConsoleMethod::WriteLineStr));
                let body = entry.body().unwrap();
                io::println("calls {}", body.find_calls(ConsoleMethod::WriteLineStr).len());

                let first = dotnet::il::emitter();
                first.ldstr("first");
                first.call(write_line);
                body.insert(0, first.finish());
                entry.set_body(body);

                let edited = entry.body().unwrap();
                io::println("{} {}", edited.size(), edited.find_calls(ConsoleMethod::WriteLineStr).len());
                let at = edited.at(2).unwrap();
                io::println("{} {} {}", at.offset, at.opcode, at.operand);
                io::println("{}", edited.instructions()[1]);
                // Rows (and so tokens) are numbered once a module is written or loaded.
                let back = dotnet::parse(m.write()?)?;
                for ty in back.all_types() {
                    for method in ty.methods() {
                        io::println("0x{:x}", method.token());
                    }
                }
                Ok(())
            }"#,
        )]);
        let out = s.run("/main.xur");
        assert!(out.ok, "{}{:?}", out.stderr, out.diagnostics);
        assert_eq!(
            out.stdout,
            "System.Console::WriteLine\ncalls 1\n5 2\n10 ldstr \"hi\"\nIL_0005: call void System.Console::WriteLine(string)\n0x6000001\n"
        );
    }

    #[test]
    fn hosts_add_modules_through_the_registry() {
        let s = session(&[(
            "/main.xur",
            "fn main() { std::io::println(\"{}\", host::greeting()); }",
        )]);
        s.registry()
            .module("host")
            .function("greeting", || "hello from the page".to_owned());
        let out = s.run("/main.xur");
        assert!(out.ok, "{}{:?}", out.stderr, out.diagnostics);
        assert_eq!(out.stdout, "hello from the page\n");
    }

    #[test]
    fn runs_dont_see_each_others_output() {
        let s = session(&[
            (
                "/a.xur",
                "fn main() { web::show(\"a\"); web::emit(\"a\", 1); }",
            ),
            ("/b.xur", "fn main() { web::show(\"b\"); }"),
        ]);
        let a = s.run("/a.xur");
        assert_eq!((a.html.len(), a.events.len()), (1, 1));
        let b = s.run("/b.xur");
        assert_eq!(b.html, ["b".to_owned()]);
        assert!(b.events.is_empty());
    }

    #[test]
    fn runs_hello_world() {
        let s = session(&[(
            "/main.xur",
            "fn main() { std::io::println(\"hi {}\", 1 + 1); std::io::eprintln(\"e\"); }",
        )]);
        let out = s.run("main.xur");
        assert!(out.ok, "{:?}", out.diagnostics);
        assert_eq!(out.stdout, "hi 2\n");
        assert_eq!(out.stderr, "e\n");
    }

    #[test]
    fn imports_from_the_filesystem() {
        let s = session(&[
            (
                "/main.xur",
                "const lib = std::import(\"./lib/math.xur\");\nfn main() { std::io::println(\"{}\", lib::double(21)); }",
            ),
            ("/lib/math.xur", "pub fn double(x: i64) -> i64 { x * 2 }"),
        ]);
        let out = s.run("/main.xur");
        assert!(out.ok, "{:?}", out.diagnostics);
        assert_eq!(out.stdout, "42\n");
    }

    #[test]
    fn use_loads_files_and_directories_from_the_filesystem() {
        let s = session(&[
            (
                "/main.xur",
                "use ::lib::math;\nuse ::plugins::first;\nuse ::plugins::first::helper as h;\n\
                 fn main() {\n\
                     let again = std::import(\"plugins/first\");\n\
                     std::io::println(\"{} {} {} {}\", math::double(21), first::run(), h::name(), again == first);\n\
                 }",
            ),
            ("/lib/math.xur", "pub fn double(x: i64) -> i64 { x * 2 }"),
            (
                "/plugins/first/lib.xur",
                "use self::helper;\nuse super::super::lib::math;\npub fn run() -> i64 { math::double(helper::seven()) }",
            ),
            (
                "/plugins/first/helper.xur",
                "pub fn seven() -> i64 { 7 }\npub fn name() -> str { \"helper\" }",
            ),
        ]);
        let out = s.run("/main.xur");
        assert!(out.ok, "{:?}", out.diagnostics);
        assert_eq!(out.stdout, "42 14 helper true\n");
    }

    #[test]
    fn the_project_root_is_the_root_of_the_filesystem() {
        let s = session(&[
            (
                "/demos/shapes/main.xur",
                "use ::shared::greeting;\nuse self::local;\n\
                 fn main() { std::io::println(\"{} {}\", greeting(), local::name()); }",
            ),
            (
                "/demos/shapes/local.xur",
                "pub fn name() -> str { \"shapes\" }",
            ),
            (
                "/demos/shapes/shared.xur",
                "pub fn greeting() -> str { \"wrong\" }",
            ),
            ("/shared.xur", "pub fn greeting() -> str { \"hello\" }"),
        ]);
        let out = s.run("demos/shapes/main.xur");
        assert!(out.ok, "{:?}", out.diagnostics);
        assert_eq!(out.stdout, "hello shapes\n");
        // The other ways of loading a program agree.
        let bytecode = s.bytecode("/demos/shapes/main.xur");
        assert!(
            bytecode.diagnostics.is_empty(),
            "{:?}",
            bytecode.diagnostics
        );
    }

    #[test]
    fn a_missing_used_file_is_located() {
        let s = session(&[("/main.xur", "use ::lib::nowhere;\nfn main() {}")]);
        let out = s.run("/main.xur");
        assert!(!out.ok);
        let diag = &out.diagnostics[0];
        assert_eq!(diag.message, "unresolved import `::lib::nowhere`");
        assert_eq!(diag.file.as_deref(), Some("/main.xur"));
        assert_eq!((diag.from, diag.to), (6, 9));
    }

    #[test]
    fn scripts_read_and_write_files() {
        let s = session(&[(
            "/main.xur",
            r#"
            use std::{fs, io};
            fn main() -> Result<(), io::Error> {
                let data = fs::read("samples/in.bin")?;
                fs::create_dir_all("out")?;
                fs::write_bytes("out/copy.bin", data)?;
                fs::write("notes.txt", "done")?;
                Ok(())
            }"#,
        )]);
        s.fs().lock().put("/samples/in.bin", vec![0x4d, 0x5a]);
        let out = s.run("/main.xur");
        assert!(out.ok, "{:?} {}", out.diagnostics, out.stderr);
        let paths: Vec<_> = out.changes.iter().map(|c| c.path.as_str()).collect();
        assert_eq!(paths, ["/notes.txt", "/out/copy.bin"]);
        assert_eq!(s.fs().lock().read("/out/copy.bin").unwrap(), [0x4d, 0x5a]);
    }

    #[test]
    fn compile_errors_are_located() {
        let s = session(&[("/main.xur", "fn main() {\n    let x = ;\n}")]);
        let out = s.run("/main.xur");
        assert!(!out.ok);
        let d = out.diagnostics.first().expect("a diagnostic");
        assert_eq!(d.level, "error");
        assert_eq!(d.file.as_deref(), Some("/main.xur"));
        assert!(d.from >= 12 && d.from <= d.to, "{d:?}");
        assert!(d.rendered.contains("main.xur"), "{}", d.rendered);
    }

    #[test]
    fn runtime_errors_are_reported() {
        let s = session(&[("/main.xur", "fn main() { std::panic(\"boom\"); }")]);
        let out = s.run("/main.xur");
        assert!(!out.ok);
        let all = format!(
            "{}{}",
            out.stderr,
            out.diagnostics
                .iter()
                .map(|d| d.rendered.as_str())
                .collect::<String>()
        );
        assert!(all.contains("boom"), "{all}");
    }

    #[test]
    fn missing_entry() {
        let out = Session::default().run("/nope.xur");
        assert!(!out.ok);
        assert!(out.stderr.contains("/nope.xur"));
    }

    #[test]
    fn time_and_log_work_without_a_host() {
        let s = session(&[(
            "/main.xur",
            r#"
            use std::{log, time};
            fn main() {
                let t = time::now();
                log::debug("hidden");
                log::subscriber().with_max_level(log::Level::Debug).init();
                log::debug("shown {}", 1);
                let _ = t.elapsed().millis();
            }"#,
        )]);
        let out = s.run("/main.xur");
        assert!(out.ok, "{:?} {}", out.diagnostics, out.stderr);
        assert!(!out.stderr.contains("hidden"));
        assert!(out.stderr.contains("shown 1"), "{}", out.stderr);
    }

    #[test]
    fn inspects_stages() {
        let s = session(&[("/main.xur", "fn main() { let x = 1; }")]);
        assert!(s.tokens("/main.xur").text.contains("<ident>"));
        assert!(s.ast("/main.xur").text.contains("Fn"));
        let bytecode = s.bytecode("/main.xur");
        assert!(bytecode.diagnostics.is_empty());
        assert!(bytecode.text.contains("main"), "{}", bytecode.text);
    }
}
