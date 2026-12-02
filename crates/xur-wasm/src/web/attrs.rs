//! The attributes a widget's struct fields can carry to shape their form
//! controls, registered with the registry's attribute system (each parsed
//! into its type here and read back by `crate::widget`).
//!
//! ```text
//! struct View {
//!     #[range(0, 4096, 16)]
//!     #[label("offset")]
//!     offset: web::Slider<u32>,
//!
//!     #[options("hexdump", "table")]
//!     mode: web::Select,
//!
//!     #[current]
//!     file: web::File,
//! }
//! ```

use facet::Facet;
use xur::resolve::AttributeKind;
use xur::runtime::registry::ModuleBuilder;

/// `#[range(min, max)]` or `#[range(min, max, step)]` (also `step = n`): a
/// slider's or number's bounds.
#[derive(Facet, Debug, Clone, PartialEq)]
pub struct Range {
    pub min: f64,
    pub max: f64,
    pub step: Option<f64>,
}

/// `#[options("a", "b", ...)]`: the choices of a `web::Select` or `web::Radio`.
#[derive(Facet, Debug, Clone, PartialEq)]
pub struct Options {
    pub values: Vec<String>,
}

/// `#[label("...")]`: what the form calls the field.
#[derive(Facet, Debug, Clone, PartialEq)]
pub struct Label {
    pub text: String,
}

/// `#[placeholder("...")]`: the hint in an empty text field.
#[derive(Facet, Debug, Clone, PartialEq)]
pub struct Placeholder {
    pub text: String,
}

/// `#[default(...)]`: what the control starts with, a string, number or bool
/// (the literal fills whichever field takes its kind).
#[derive(Facet, Debug, Clone, PartialEq)]
pub struct Default {
    pub text: Option<String>,
    pub int: Option<i64>,
    pub float: Option<f64>,
    pub flag: Option<bool>,
}

/// `#[current]`: a `web::File` starts as the file being viewed (the active
/// editor tab, or what the app shows), when there is one.
#[derive(Facet, Debug, Clone, PartialEq)]
pub struct Current {}

pub fn register(module: &mut ModuleBuilder<'_>) {
    module
        .register_attribute::<Range>("range", AttributeKind::Field)
        .register_attribute::<Options>("options", AttributeKind::Field)
        .register_attribute::<Label>("label", AttributeKind::Field)
        .register_attribute::<Placeholder>("placeholder", AttributeKind::Field)
        .register_attribute::<Default>("default", AttributeKind::Field)
        .register_attribute::<Current>("current", AttributeKind::Field);
}
