//! Compile-time macro expansion: Rust code registered with the `Registry`
//! inspects annotated items and emits xur source that gets parsed and spliced
//! into the module before name resolution.

use xur_ast::Item;
use xur_span::Span;

/// Build xur source from inline xur syntax with `#ident` interpolation — the
/// ergonomic alternative to `format!` for writing expanders. See its crate docs.
/// Values interpolate through [`ToXur`]; both are in scope from this module.
pub use xur_macros::xur_quote;

/// A registered macro expander that transforms annotated items at compile time.
///
/// Expanders receive a [`MacroTrigger`] describing the annotated item and
/// return xur source text. The source is parsed as module items and added
/// alongside the original item before name resolution runs.
pub trait MacroExpander: Send + Sync {
    fn expand(&self, trigger: &MacroTrigger) -> Result<String, MacroError>;
}

/// The annotated item a macro is being asked to expand.
#[derive(Debug, Clone)]
pub struct MacroTrigger<'a> {
    /// Key-value pairs from the top-level attribute, e.g.
    /// `#[il2cpp_proxy(asm="X", class="Y")]` → `[("asm","X"), ("class","Y")]`.
    /// A name alone is a pair with an empty value.
    pub attr_args: Vec<(String, String)>,
    /// The plain literals of the top-level attribute, in order: `["a", "1"]`
    /// for `#[name("a", 1)]`.
    pub attr_literals: Vec<String>,
    /// Whether this is a struct or impl block, with their metadata.
    pub kind: TriggerKind,
    /// The raw AST item, for expanders that need more than the extracted
    /// metadata.
    pub item: &'a Item,
}

/// What kind of item triggered the expansion.
#[derive(Debug, Clone)]
pub enum TriggerKind {
    Struct {
        name: String,
        fields: Vec<MacroField>,
    },
    Impl {
        self_ty: String,
        functions: Vec<MacroFn>,
    },
}

/// A field of the annotated struct.
#[derive(Debug, Clone)]
pub struct MacroField {
    pub name: String,
    pub ty: String,
    pub attrs: Vec<MacroAttr>,
}

/// A function inside an annotated impl block.
#[derive(Debug, Clone)]
pub struct MacroFn {
    pub name: String,
    pub attrs: Vec<MacroAttr>,
    pub params: Vec<MacroParam>,
}

/// A parameter of a function inside an annotated impl block.
#[derive(Debug, Clone)]
pub struct MacroParam {
    pub name: String,
    pub ty: String,
}

/// The arguments of an attribute as a macro is given them: literals are
/// text (a string's contents, a number's digits).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct MacroArguments {
    /// `name = literal` pairs, and names alone with an empty value. A name
    /// of several segments is joined with `::`.
    pub pairs: Vec<(String, String)>,
    /// Plain literals, in order.
    pub literals: Vec<String>,
}

/// A parsed attribute on a field or function.
#[derive(Debug, Clone)]
pub struct MacroAttr {
    pub name: String,
    /// Key-value pairs for `#[name(k1="v1", k2="v2")]`.
    pub args: Vec<(String, String)>,
    /// The plain literals of `#[name("a", 1)]`, in order.
    pub literals: Vec<String>,
    /// The value for `#[name="value"]` (NameValue form).
    pub value: Option<String>,
}

impl MacroAttr {
    /// The value: either the NameValue `#[name="val"]` form or the `name`
    /// key from `#[name(name="val")]`.
    pub fn value_or_name_arg(&self) -> Option<&str> {
        self.value.as_deref().or_else(|| self.arg("name"))
    }

    pub fn arg(&self, key: &str) -> Option<&str> {
        self.args
            .iter()
            .find(|(k, _)| k == key)
            .map(|(_, v)| v.as_str())
    }

    pub fn arg_or<'a>(&'a self, key: &str, default: &'a str) -> &'a str {
        self.arg(key).unwrap_or(default)
    }

    /// Whether a bare word is present in the args, e.g. `static` in
    /// `#[il2cpp_field(name="x", static)]`.
    pub fn has_flag(&self, flag: &str) -> bool {
        self.args.iter().any(|(k, v)| k == flag && v.is_empty())
    }
}

/// An error produced by a macro expander.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MacroError {
    pub message: String,
    pub span: Option<Span>,
}

impl std::fmt::Display for MacroError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for MacroError {}

impl MacroError {
    pub fn new(message: impl Into<String>) -> Self {
        Self {
            message: message.into(),
            span: None,
        }
    }

    pub fn with_span(message: impl Into<String>, span: Span) -> Self {
        Self {
            message: message.into(),
            span: Some(span),
        }
    }
}

/// How a value is rendered into generated xur source by [`xur_quote!`].
///
/// Names, types, and expression fragments implement this to append themselves as
/// **raw text** (`health`, `mono::Field<f32>`). A value that must appear as a xur
/// **string literal** is wrapped in [`Str`], which quotes and escapes it.
pub trait ToXur {
    /// Appends this value's xur rendering to `out`.
    fn to_xur(&self, out: &mut String);
}

impl ToXur for str {
    fn to_xur(&self, out: &mut String) {
        out.push_str(self);
    }
}

impl ToXur for String {
    fn to_xur(&self, out: &mut String) {
        out.push_str(self);
    }
}

impl<T: ToXur + ?Sized> ToXur for &T {
    fn to_xur(&self, out: &mut String) {
        (**self).to_xur(out);
    }
}

macro_rules! to_xur_via_display {
    ($($t:ty),*) => {$(
        impl ToXur for $t {
            fn to_xur(&self, out: &mut String) {
                use std::fmt::Write as _;
                let _ = write!(out, "{self}");
            }
        }
    )*};
}
to_xur_via_display!(i64, u64, usize, isize, i32, u32, bool);

/// Wraps a value so [`xur_quote!`] emits it as a quoted, escaped xur string
/// literal: `Str("a\"b")` renders `"a\"b"`. Line breaks and other control
/// characters are written as escapes, so the literal stays on one line and
/// reads back as exactly the wrapped text.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Str<S: AsRef<str>>(pub S);

impl<S: AsRef<str>> ToXur for Str<S> {
    fn to_xur(&self, out: &mut String) {
        use std::fmt::Write as _;
        out.push('"');
        for c in self.0.as_ref().chars() {
            match c {
                '"' | '\\' => {
                    out.push('\\');
                    out.push(c);
                }
                '\n' => out.push_str("\\n"),
                '\r' => out.push_str("\\r"),
                '\t' => out.push_str("\\t"),
                '\0' => out.push_str("\\0"),
                c if c.is_control() => {
                    let _ = write!(out, "\\u{{{:X}}}", u32::from(c));
                }
                c => out.push(c),
            }
        }
        out.push('"');
    }
}

#[cfg(test)]
mod tests {
    use xur_ast::{ExprKind, LitKind};

    use super::*;

    /// What the string literal `Str(text)` renders reads back as.
    fn round_trip(text: &str) -> String {
        let mut source = String::new();
        Str(text).to_xur(&mut source);
        assert_eq!(source.lines().count(), 1, "{source:?}");
        let mut parser = xur_parser::Parser::new(&source);
        let expr = parser.parse_expr().unwrap();
        let diags = parser.finish();
        assert!(diags.is_empty(), "{source:?}: {diags:#?}");
        match expr.kind {
            ExprKind::Lit(lit) => match lit.kind {
                LitKind::Str(value) => value.to_string(),
                other => panic!("{source:?} is not a string: {other:?}"),
            },
            other => panic!("{source:?} is not a literal: {other:?}"),
        }
    }

    #[test]
    fn quoted_strings_read_back_as_the_text_they_wrap() {
        for text in [
            "plain",
            "say \"hi\" \\ back",
            "two\nlines\r\n",
            "tab\there",
            "nul\0 bell\u{7} escape\u{1b} next-line\u{85}",
            "α 𝒳 {} {name}",
            "",
        ] {
            assert_eq!(round_trip(text), text);
        }
        let mut source = String::new();
        Str("a\nb\u{1b}").to_xur(&mut source);
        assert_eq!(source, r#""a\nb\u{1B}""#);
    }

    #[test]
    fn a_macro_error_is_an_error_value() {
        let error: Box<dyn std::error::Error> = Box::new(MacroError::new("no such field"));
        assert_eq!(error.to_string(), "no such field");
    }
}

#[cfg(test)]
mod quote_tests {
    use xur_ast::NodeIdGen;
    use xur_span::SourceMap;

    use super::*;

    #[test]
    fn quoted_attributes_and_map_literals_parse_as_xur() {
        let name = "Health";
        let key = Str("armor\n");
        let source = xur_quote! {
            #![disable_jit]
            #[repr(u8)]
            enum #name { Low, High = 7 }
            fn defaults() {
                let plain = #{ "health": 100 };
                #{ #key: 0, "tags": #{} }
            }
        };
        let mut source_map = SourceMap::new();
        let file = source_map.add_file("quoted.xur", source);
        let (module, diags) = xur_parser::parse_file(&file, &mut NodeIdGen::default());
        assert!(diags.is_empty(), "{}: {diags:#?}", file.src);
        assert_eq!(module.attrs.len(), 1);
        assert_eq!(module.items.len(), 2);
        assert_eq!(module.items[0].attrs.len(), 1);
    }
}
