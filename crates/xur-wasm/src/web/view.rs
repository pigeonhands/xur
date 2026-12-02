//! `web::view`: what the page is showing, so a script can work on it. The
//! page sets it before each run ([`crate::session::Session::set_view`]):
//! the file being viewed, the files it has open, and what's selected in it
//! (for a disassembler, an address range; for an editor, the cursor).
//!
//! ```text
//! use std::fs;
//!
//! fn main() {
//!     let Some(path) = web::view::current() else { return; };
//!     let bytes = fs::read(path)?;
//!     if let Some(sel) = web::view::selection() {
//!         println!("{} bytes, selection {:?}", bytes.len(), sel);
//!     }
//! }
//! ```

use std::sync::{Arc, Mutex, PoisonError};

use xur::runtime::{Registry, Value};

/// What the page is showing.
#[derive(Clone, Debug, Default, PartialEq, serde::Deserialize)]
#[serde(default)]
pub struct View {
    /// The file being viewed, if any.
    pub current: Option<String>,
    /// The files the page has open (its tabs).
    pub files: Vec<String>,
    /// What's selected, as the page describes it (a JSON object, or null).
    pub selection: Option<serde_json::Value>,
}

/// The view, shared between the session and the registry it builds.
#[derive(Clone, Default)]
pub struct SharedView(Arc<Mutex<View>>);

impl SharedView {
    pub fn set(&self, view: View) {
        *self.0.lock().unwrap_or_else(PoisonError::into_inner) = view;
    }

    pub fn get(&self) -> View {
        self.0
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }
}

pub fn register(registry: &Registry, view: &SharedView) {
    let mut module = registry.module("web::view");
    let v = view.clone();
    module.function("current", move || v.get().current);
    let v = view.clone();
    module.function("files", move || v.get().files);
    let v = view.clone();
    // `Some(record)` (from the page's JSON), or `None`.
    module.raw_function("selection", move |cx, _args| {
        Ok(match v.get().selection {
            None | Some(serde_json::Value::Null) => Value::adt(cx.lang().none, Vec::new()),
            Some(selection) => {
                let value = xur::std::json::parse_str(cx, &selection.to_string())?;
                Value::adt(cx.lang().some, vec![value])
            }
        })
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::session::Session;

    fn run(view: Option<View>, body: &str) -> String {
        let session = Session::default();
        if let Some(view) = view {
            session.set_view(view);
        }
        let src = format!("use std::io;\nfn main() {{\n{body}\n}}");
        session.fs().lock().put("/main.xur", src.into_bytes());
        let out = session.run("/main.xur");
        assert!(
            out.ok,
            "{}{}",
            out.stderr,
            out.diagnostics
                .iter()
                .map(|d| d.rendered.as_str())
                .collect::<String>()
        );
        out.stdout
    }

    #[test]
    fn scripts_see_the_view() {
        let view = View {
            current: Some("/bin/app.exe".into()),
            files: vec!["/bin/app.exe".into(), "/main.xur".into()],
            selection: Some(serde_json::json!({ "address": 4096, "kind": "code" })),
        };
        let out = run(
            Some(view),
            r#"
            io::println("{}", web::view::current().unwrap());
            io::println("{}", web::view::files().len());
            let sel = web::view::selection().unwrap();
            io::println("{}", sel.address);
            io::println("{}", sel.kind);
            "#,
        );
        assert_eq!(out, "/bin/app.exe\n2\n4096\ncode\n");
    }

    #[test]
    fn nothing_viewed_is_none() {
        let out = run(
            None,
            r#"
            io::println("{}", web::view::current().is_none());
            io::println("{}", web::view::files().len());
            io::println("{}", web::view::selection().is_none());
            "#,
        );
        assert_eq!(out, "true\n0\ntrue\n");
    }
}
