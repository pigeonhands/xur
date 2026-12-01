//! `web`: render HTML into the page's output window.
//!
//! Helpers build `web::Node`s (HTML fragments) that nest; text arguments
//! are escaped, so only `web::raw` inserts markup as written. `web::show`
//! appends a node to the run's output, which the page draws in a sandboxed
//! frame with a stylesheet for the `xw-*` classes the helpers use.
//!
//! ```text
//! web::show(web::row([
//!     web::card("DOS header", web::kv(#{"magic": "MZ", "e_lfanew": 0x80})),
//!     web::card(".text", web::hexdump(text, 0x400)),
//! ]));
//! ```

mod data;
mod layout;

use std::sync::{Arc, Mutex, PoisonError};

use facet::Facet;
use xur::runtime::convert::into_value;
use xur::runtime::registry::XurType;
use xur::runtime::{Context, Registry, RunResult, RuntimeError, Value, lock};

/// An HTML fragment.
#[derive(Facet, Clone)]
#[facet(opaque)]
pub struct Node(String);

impl std::fmt::Display for Node {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

/// What a run has shown so far.
#[derive(Clone, Default)]
pub struct Render(Arc<Mutex<Vec<String>>>);

impl Render {
    fn push(&self, html: String) {
        self.0
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .push(html);
    }

    fn clear(&self) {
        self.0
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clear();
    }

    pub fn take(&self) -> Vec<String> {
        std::mem::take(&mut self.0.lock().unwrap_or_else(PoisonError::into_inner))
    }
}

pub fn register(registry: &Registry, render: &Render) {
    let mut module = registry.module("web");
    module.ty::<Node>("Node");

    let r = render.clone();
    module.raw_function_returns_xur("show", XurType::UNIT, move |cx, args| {
        for arg in args {
            r.push(html_of(cx, arg)?);
        }
        Ok(Value::Unit)
    });
    let r = render.clone();
    module.raw_function_returns_xur("clear", XurType::UNIT, move |_cx, _args| {
        r.clear();
        Ok(Value::Unit)
    });
    module
        .named_raw_function("raw", &["html"], |cx, args| match args {
            [Value::Str(html)] => node(cx, html.to_string()),
            _ => Err(RuntimeError::new("`web::raw` takes a string of HTML")),
        })
        .named_raw_function("text", &["value"], |cx, args| {
            let [value] = args else {
                return Err(RuntimeError::new("`web::text` takes one value"));
            };
            let text = text_of(cx, value);
            node(
                cx,
                format!("<span class=\"xw-text\">{}</span>", escape(&text)),
            )
        });

    layout::register(&mut module);
    data::register(&mut module);
}

/// Wraps `html` as a `web::Node` value.
fn node(cx: &mut dyn Context, html: String) -> RunResult<Value> {
    into_value(cx, Node(html))
}

/// The HTML for a value used as content: a node as it is, a list as its
/// items one after another, anything else as escaped text.
fn html_of(cx: &mut dyn Context, value: &Value) -> RunResult<String> {
    match value {
        Value::Native(obj) => match obj.with(|n: &Node| n.0.clone()) {
            Some(html) => Ok(html),
            None => Ok(escape(&cx.display(value))),
        },
        Value::List(items) => {
            let items = lock(items).clone();
            items.iter().map(|item| html_of(cx, item)).collect()
        }
        Value::Unit => Ok(String::new()),
        other => Ok(escape(&text_of(cx, other))),
    }
}

/// The items of a list argument.
fn list_arg(value: &Value, what: &str) -> RunResult<Vec<Value>> {
    match value {
        Value::List(items) => Ok(lock(items).clone()),
        Value::Tuple(items) => Ok(items.to_vec()),
        _ => Err(RuntimeError::new(format!("{what} takes a list"))),
    }
}

/// How a value reads as text: strings without quotes, the rest as `{}`.
fn text_of(cx: &mut dyn Context, value: &Value) -> String {
    match value {
        Value::Str(s) => s.to_string(),
        other => cx.display(other),
    }
}

/// Escapes text for use in HTML content and attribute values.
pub fn escape(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for c in text.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&#39;"),
            c => out.push(c),
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::session::Session;

    /// Runs `body` as `main` and returns what it showed.
    pub(super) fn shown(body: &str) -> String {
        let session = Session::default();
        let src = format!("fn main() {{\n{body}\n}}");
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
        out.html.concat()
    }

    #[test]
    fn escapes_text() {
        assert_eq!(
            escape("<a href=\"x\">&'"),
            "&lt;a href=&quot;x&quot;&gt;&amp;&#39;"
        );
    }

    #[test]
    fn show_escapes_strings_but_not_raw() {
        assert_eq!(
            shown(r#"web::show("<script>x</script>"); web::show(web::raw("<b>ok</b>"));"#),
            "&lt;script&gt;x&lt;/script&gt;<b>ok</b>"
        );
    }

    #[test]
    fn clear_drops_earlier_output() {
        assert_eq!(
            shown(r#"web::show("a"); web::clear(); web::show(web::text(1));"#),
            "<span class=\"xw-text\">1</span>"
        );
    }
}
