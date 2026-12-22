//! The handles scripts hold on egui's context and on the `Ui` a container
//! is being drawn into.

use std::ptr::NonNull;
use std::sync::{Arc, Mutex, TryLockError};

use egui::Context;
use facet::Facet;
use xur_runtime::{RunResult, RuntimeError, Value, lock};

/// A script's handle on the egui context. The context is itself a shared
/// handle, so this stays usable for as long as the script keeps it.
#[derive(Facet, Clone)]
#[facet(opaque)]
pub struct EguiCtx(Context);

impl EguiCtx {
    pub fn from_ctx(ctx: &Context) -> Self {
        Self(ctx.clone())
    }

    pub fn ctx(&self) -> &Context {
        &self.0
    }
}

impl std::fmt::Display for EguiCtx {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Ctx")
    }
}

/// The `Ui` a handle stands for while its body runs; `None` once the body
/// has returned.
struct UiSlot(Option<NonNull<egui::Ui>>);

// SAFETY: the pointer is only dereferenced under the slot's mutex, by one
// thread at a time, and `egui::Ui` is `Send`.
unsafe impl Send for UiSlot {}

/// The claim the `Send` impl above rests on.
const _: fn() = || {
    fn assert_send<T: Send>() {}
    assert_send::<egui::Ui>();
};

/// A script's handle on the `Ui` a body is drawing into.
///
/// The `Ui` is borrowed from egui for one call of the body, while a script
/// can keep the handle for as long as it likes and copy it freely. So the
/// handle is only good inside [`EguiUi::scope`]: afterwards, and while a
/// container method is already drawing through it, using it is an error
/// instead of a dangling or aliased `&mut Ui`.
#[derive(Facet, Clone)]
#[facet(opaque)]
pub struct EguiUi(Arc<Mutex<UiSlot>>);

impl EguiUi {
    /// Runs `body` with a handle on `ui`. The handle (and every copy of it)
    /// stops working when `body` returns or unwinds.
    pub fn scope<R>(ui: &mut egui::Ui, body: impl FnOnce(EguiUi) -> R) -> R {
        /// Empties the slot, waiting out a use on another thread.
        struct Close(Arc<Mutex<UiSlot>>);
        impl Drop for Close {
            fn drop(&mut self) {
                lock(&self.0).0 = None;
            }
        }
        let slot = Arc::new(Mutex::new(UiSlot(Some(NonNull::from(ui)))));
        let _close = Close(Arc::clone(&slot));
        body(EguiUi(slot))
    }

    /// Runs `draw` on the `Ui`. An error when the handle's body has returned,
    /// or when the `Ui` is in use: a container method (`horizontal`, `grid`,
    /// ...) holds it until its own body returns, and inside that body the
    /// `Ui` to draw on is the one the body was given.
    pub fn with_ui<R>(&self, draw: impl FnOnce(&mut egui::Ui) -> R) -> RunResult<R> {
        let slot = match self.0.try_lock() {
            Ok(slot) => slot,
            Err(TryLockError::Poisoned(poisoned)) => poisoned.into_inner(),
            Err(TryLockError::WouldBlock) => {
                return Err(RuntimeError::new(
                    "this `Ui` is in use by a container that is drawing its body: \
                     draw on the `Ui` the body was given",
                ));
            }
        };
        let Some(mut ui) = slot.0 else {
            return Err(RuntimeError::new(
                "this `Ui` is used after the body it was given to returned",
            ));
        };
        // SAFETY: the slot holds the pointer only while `scope` is running,
        // where it came from a live `&mut Ui`; `scope` empties the slot under
        // this same lock before that borrow ends, and the lock is held for
        // the whole of `draw`, so this is the only reference to the `Ui`.
        Ok(draw(unsafe { ui.as_mut() }))
    }
}

impl std::fmt::Display for EguiUi {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Ui")
    }
}

pub fn with_ctx(
    val: &Value,
    f: impl FnOnce(&Context) -> Result<Value, RuntimeError>,
) -> Result<Value, RuntimeError> {
    let Value::Native(obj) = val else {
        return Err(RuntimeError::new("expected a `Ctx`"));
    };
    let context = obj
        .with(|wrapper: &EguiCtx| wrapper.ctx().clone())
        .ok_or_else(|| RuntimeError::new("expected a `Ctx`"))?;
    f(&context)
}

pub fn with_ui(
    val: &Value,
    f: impl FnOnce(&mut egui::Ui) -> Result<Value, RuntimeError>,
) -> Result<Value, RuntimeError> {
    let Value::Native(obj) = val else {
        return Err(RuntimeError::new("expected a `Ui`"));
    };
    let handle = obj
        .with(|wrapper: &EguiUi| wrapper.clone())
        .ok_or_else(|| RuntimeError::new("expected a `Ui`"))?;
    handle.with_ui(f)?
}

/// A texture id handed to Xur scripts. Mirrors `egui::TextureId`: a `Managed`
/// texture is one uploaded to egui (e.g. `load_texture_rgba`), a `User` texture
/// is a native game texture registered by a backend (e.g. a Unity texture). The
/// `image` widget renders either; scripts just hold and pass it.
#[derive(Facet, Clone, Copy, PartialEq)]
#[repr(u8)]
pub enum Texture {
    Managed(i64),
    User(i64),
}

impl Texture {
    /// The egui texture id this handle refers to.
    pub fn texture_id(self) -> egui::TextureId {
        match self {
            Texture::Managed(id) => egui::TextureId::Managed(id as u64),
            Texture::User(id) => egui::TextureId::User(id as u64),
        }
    }
}
