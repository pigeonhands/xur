//! The JavaScript API: a `XurSession` class over [`Session`].

use serde::Serialize;
use wasm_bindgen::prelude::*;

use crate::session::Session;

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
    "std::hash",
    "std::decimal",
    "std::random",
    "std::datetime",
    "std::re::asm",
    "std::re::demangle",
    "std::re::image",
    "std::re::dotnet",
    "web",
];

fn to_js(value: &impl Serialize) -> JsValue {
    value
        .serialize(&serde_wasm_bindgen::Serializer::json_compatible())
        .unwrap_or(JsValue::NULL)
}

#[wasm_bindgen]
pub struct XurSession(Session);

#[wasm_bindgen]
impl XurSession {
    #[wasm_bindgen(constructor)]
    pub fn new() -> Self {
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

    /// Runs the program rooted at `entry`; returns a `RunOutput`.
    pub fn run(&self, entry: &str) -> JsValue {
        to_js(&self.0.run(entry))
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
