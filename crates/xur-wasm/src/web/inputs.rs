//! The input types a widget's `web_widget` function can take: each one
//! tells the page which control to show for a value, and holds what the
//! user entered, read back with `get()`.
//!
//! ```text
//! struct Opts {
//!     #[range(0, 100)]
//!     volume: web::Slider<u8>,
//!
//!     notes: web::TextArea,
//!
//!     #[options("hex", "text")]
//!     view: web::Select,
//! }
//! fn web_widget(opts: Opts) -> web::Node {
//!     web::kv([("volume", opts.volume.get()), ("view", opts.view.get())])
//! }
//! ```

use facet::Facet;
use xur::runtime::desc::T;
use xur::runtime::registry::ModuleBuilder;
use xur::runtime::{Dyn, NativeObject, Registry, Value};

macro_rules! inputs {
    ($($ty:ident $name:literal),* $(,)?) => {
        pub fn register(module: &mut ModuleBuilder<'_>) {
            $(
                module
                    .ty_named::<$ty>($name)
                    .method("get", |input: &$ty| -> Dyn<T> { Dyn::new(input.0.clone()) });
            )*
            module
                .ty::<File>()
                .method("get", |file: &File| -> Dyn<T> { Dyn::new(file.data.clone()) })
                .method("name", |file: &File| -> String { file.name.clone() });
        }

        /// Whether `name` (such as `Slider`) is one of the input types.
        pub fn is_input(name: &str) -> bool {
            matches!(name, $($name)|* | "File")
        }

        /// `value` wrapped as the input type `name` (not `File`).
        pub fn make(registry: &Registry, name: &str, value: Value) -> Option<Value> {
            let type_args = value.builtin_type().into_iter().collect();
            let (ty, object): (_, Box<dyn std::any::Any + Send>) = match name {
                $($name => (registry.type_of_shape($ty::SHAPE)?, Box::new($ty(value))),)*
                _ => return None,
            };
            let object = NativeObject::with_type_args(ty, object, type_args);
            Some(Value::Native(object.into()))
        }
    };
}

inputs! {
    Slider "Slider",
    TextArea "TextArea",
    Password "Password",
    Select "Select",
    Radio "Radio",
    Color "Color",
    Date "Date",
    Hex "Hex",
}

/// A number picked with a slider: `web::Slider<u8>` or `web::Slider<f64>`.
/// `#[range(min, max)]` (and an optional step) on the field sets its bounds.
#[derive(Facet, Clone)]
#[facet(opaque)]
pub struct Slider(Value);

/// Text over several lines.
#[derive(Facet, Clone)]
#[facet(opaque)]
pub struct TextArea(Value);

/// Text shown as dots.
#[derive(Facet, Clone)]
#[facet(opaque)]
pub struct Password(Value);

/// One of the field's `#[options("a", "b")]`, from a dropdown.
#[derive(Facet, Clone)]
#[facet(opaque)]
pub struct Select(Value);

/// One of the field's `#[options("a", "b")]`, as radio buttons.
#[derive(Facet, Clone)]
#[facet(opaque)]
pub struct Radio(Value);

/// A colour, as `#rrggbb`.
#[derive(Facet, Clone)]
#[facet(opaque)]
pub struct Color(Value);

/// A date, as `YYYY-MM-DD`.
#[derive(Facet, Clone)]
#[facet(opaque)]
pub struct Date(Value);

/// Bytes typed as hex.
#[derive(Facet, Clone)]
#[facet(opaque)]
pub struct Hex(Value);

/// A file the user picked or uploaded: `get()` is its bytes, `name()` its
/// name.
#[derive(Facet, Clone)]
#[facet(opaque)]
pub struct File {
    name: String,
    data: Value,
}

/// A `web::File` value.
pub fn make_file(registry: &Registry, name: String, data: Vec<u8>) -> Option<Value> {
    let ty = registry.type_of_shape(File::SHAPE)?;
    let file = File {
        name,
        data: Value::bytes(data),
    };
    Some(Value::Native(NativeObject::new(ty, Box::new(file)).into()))
}
