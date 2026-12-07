//! The JavaScript API: a `XurSession` class over [`Session`].

use std::cell::RefCell;

use serde::Serialize;
use wasm_bindgen::prelude::*;

use crate::session::Session;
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
    pub fn call_widget(&self, path: &str, values: JsValue) -> JsValue {
        let values: serde_json::Value =
            serde_wasm_bindgen::from_value(values).unwrap_or(serde_json::Value::Null);
        to_js(&self.0.call_widget(path, &values))
    }

    /// Calls the script's `function` with `value` as its arguments (what a
    /// `web::action` link carries); a `RunOutput`.
    pub fn call(&self, path: &str, function: &str, value: JsValue) -> JsValue {
        let value: serde_json::Value =
            serde_wasm_bindgen::from_value(value).unwrap_or(serde_json::Value::Null);
        to_js(&self.0.call(path, function, &value))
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
