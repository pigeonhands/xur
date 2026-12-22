//! The JavaScript API: a `XurSession` class over [`Session`].

use std::cell::RefCell;

use serde::Serialize;
use wasm_bindgen::prelude::*;

use crate::session::{RunOutput, Session};
use crate::web::{Event, EventSink};

thread_local! {
    /// The page's `web::emit` handler (wasm is single-threaded).
    static EVENT_HANDLER: RefCell<Option<js_sys::Function>> = const { RefCell::new(None) };
}

/// Passes an event to the page's handler.
fn send_event(event: &Event) {
    EVENT_HANDLER.with(|handler| {
        if let Some(handler) = &*handler.borrow() {
            // A throwing handler mustn't stop the script.
            let _ = handler.call1(&JsValue::NULL, &to_js(event));
        }
    });
}

#[wasm_bindgen(start)]
fn start() {
    console_error_panic_hook::set_once();
}

/// The modules this build provides beyond the core language, for the page
/// to list. Keep in step with the xur-std features in Cargo.toml and the
/// modules in `crate::std` and `crate::web`.
const MODULES: &[&str] = &[
    "std::io",
    "std::fs (in-memory)",
    "std::path",
    "std::time",
    "std::log",
    "std::mem",
    "std::reflect",
    "std::regex",
    "std::json",
    "std::http (CORS)",
    "std::hash",
    "std::decimal",
    "std::random",
    "std::datetime",
    "std::re::asm",
    "std::re::demangle",
    "std::re::image",
    "std::re::dotnet",
    "std::re::dotnet::vm",
    "std::re::dotnet::obf",
    "std::re::dotnet::deob",
    "std::re::dotnet::nuget",
    "web",
];

/// A value the page passed, as JSON. `Err` says why it is not: a function,
/// a symbol, a number JSON has no way to write.
fn from_js(value: JsValue, what: &str) -> Result<serde_json::Value, String> {
    serde_wasm_bindgen::from_value(value).map_err(|error| format!("{what}: {error}"))
}

fn to_js(value: &impl Serialize) -> JsValue {
    value
        .serialize(&serde_wasm_bindgen::Serializer::json_compatible())
        .unwrap_or(JsValue::NULL)
}

#[wasm_bindgen]
pub struct XurSession(Session);

// Not exported to JavaScript: for a host crate's own `#[wasm_bindgen]`
// functions, which can take `&XurSession` and add modules to its registry.
impl XurSession {
    /// The session behind this object.
    pub fn session(&self) -> &Session {
        &self.0
    }
}

#[wasm_bindgen]
impl XurSession {
    #[wasm_bindgen(constructor)]
    pub fn new() -> Self {
        crate::http::install();
        Self(Session::default())
    }

    /// Adds or replaces a file (not recorded as a change).
    pub fn put(&self, path: &str, data: &[u8]) {
        self.0.fs().lock().put(path, data.to_vec());
    }

    /// A file's bytes, or `undefined`.
    pub fn get(&self, path: &str) -> Option<Vec<u8>> {
        self.0.fs().lock().read(path).ok()
    }

    /// Removes a file or directory tree (not recorded as a change).
    pub fn delete(&self, path: &str) {
        self.0.fs().lock().delete(path);
    }

    pub fn clear(&self) {
        self.0.fs().lock().clear();
    }

    /// Every file path.
    pub fn list(&self) -> Vec<String> {
        self.0.fs().lock().paths().map(str::to_owned).collect()
    }

    /// Calls `handler({ name, data })` for each `web::emit` as a run makes
    /// it (the events are also in the `RunOutput`); `undefined` stops.
    pub fn set_event_handler(&mut self, handler: Option<js_sys::Function>) {
        let sink = handler.is_some().then_some(send_event as EventSink);
        EVENT_HANDLER.with(|slot| *slot.borrow_mut() = handler);
        self.0.set_event_sink(sink);
    }

    /// Runs the program rooted at `entry`; returns a `RunOutput`.
    pub fn run(&self, entry: &str) -> JsValue {
        to_js(&self.0.run(entry))
    }

    /// The form for the widget script at `path`: a `WidgetSchema`.
    pub fn widget_schema(&self, path: &str) -> JsValue {
        to_js(&self.0.widget_schema(path))
    }

    /// Calls the widget script's `web_widget` with `values` (an object by
    /// parameter name); returns a `RunOutput` whose last `html` is the node
    /// it returned.
    ///
    /// Values that are not plain data are an error in the output, and
    /// nothing is called.
    pub fn call_widget(&self, path: &str, values: JsValue) -> JsValue {
        match from_js(values, "the form's values") {
            Ok(values) => to_js(&self.0.call_widget(path, &values)),
            Err(error) => to_js(&RunOutput::refused(&error)),
        }
    }

    /// Calls the script's `function` with `value` as its arguments (what a
    /// `web::action` link carries); a `RunOutput`.
    pub fn call(&self, path: &str, function: &str, value: JsValue) -> JsValue {
        match from_js(value, "the call's value") {
            Ok(value) => to_js(&self.0.call(path, function, &value)),
            Err(error) => to_js(&RunOutput::refused(&error)),
        }
    }

    /// Type-checks the program rooted at `entry` without running it;
    /// returns an array of `Diagnostic`, empty if nothing is wrong. With
    /// `strict`, also what is suspicious rather than sure to fail.
    pub fn check(&self, entry: &str, strict: bool) -> JsValue {
        to_js(&self.0.check(entry, strict))
    }

    /// Limits each run to `budget` bytecode instructions, so a program
    /// that never ends comes back with an error; `undefined` removes the
    /// limit. A run blocks its thread, so this is the way to stop one.
    pub fn set_instruction_budget(&mut self, budget: Option<f64>) {
        // A count: whole and not negative.
        let budget = budget.map(|budget| budget.max(0.0) as u64);
        self.0.set_instruction_budget(budget);
    }

    /// How deeply a run's calls may nest before it stops with an error
    /// instead of overflowing the module's stack.
    pub fn set_max_call_depth(&mut self, depth: u32) {
        self.0.set_max_call_depth(depth as usize);
    }

    pub fn tokens(&self, path: &str) -> JsValue {
        to_js(&self.0.tokens(path))
    }

    pub fn ast(&self, path: &str) -> JsValue {
        to_js(&self.0.ast(path))
    }

    pub fn bytecode(&self, entry: &str) -> JsValue {
        to_js(&self.0.bytecode(entry))
    }

    pub fn modules() -> Vec<String> {
        MODULES.iter().map(|m| (*m).to_owned()).collect()
    }

    pub fn version() -> String {
        env!("CARGO_PKG_VERSION").to_owned()
    }
}

impl Default for XurSession {
    fn default() -> Self {
        Self::new()
    }
}
