//! Xur in the browser.
//!
//! A [`Session`] owns an in-memory filesystem that the page fills (and
//! persists) and runs programs against it with xur-std built without its
//! host-OS modules, plus browser versions of `std::fs`, `std::time` and
//! `std::log`, and the `web` module for rendering HTML. The wasm-bindgen
//! API is in `bindings`; everything else is plain Rust and tested natively.

mod check;
#[cfg(target_arch = "wasm32")]
mod http;
mod modules;
pub mod session;
mod std;
pub mod vfs;
pub mod web;
pub mod widget;

#[cfg(target_arch = "wasm32")]
mod bindings;

#[cfg(target_arch = "wasm32")]
pub use bindings::XurSession;
pub use session::{Diagnostic, Inspection, RunOutput, Session, WidgetSchema};

#[cfg(test)]
mod tests;
/// The xur this crate is built with, for hosts adding modules ([`Session::registry`]).
pub use xur;
