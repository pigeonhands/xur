//! The script-facing wrappers of Il2Cpp runtime values.

use std::ffi::c_void;

use facet::Facet;
use hao_il2cpp_runtime as rt;

// ---------------------------------------------------------------------------
// Opaque wrappers
// ---------------------------------------------------------------------------

#[derive(Facet, Clone)]
#[facet(opaque)]
pub(super) struct XurUnitySdk;

impl std::fmt::Display for XurUnitySdk {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Il2Cpp")
    }
}

#[derive(Facet, Clone)]
#[facet(opaque)]
pub(super) struct XurUnityClass(pub(super) rt::Class);

impl XurUnityClass {
    pub(super) fn new(class: &rt::Class) -> Self {
        Self(*class)
    }

    pub(super) fn class(&self) -> rt::Class {
        self.0
    }
}

impl std::fmt::Display for XurUnityClass {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let class = self.class();
        write!(f, "Class({}.{})", class.namespace(), class.name())
    }
}

#[derive(Facet, Clone)]
#[facet(opaque)]
pub(super) struct XurUnityField(pub(super) rt::Field);

impl XurUnityField {
    pub(super) fn new(field: &rt::Field) -> Self {
        Self(*field)
    }

    pub(super) fn field(&self) -> rt::Field {
        self.0
    }
}

impl std::fmt::Display for XurUnityField {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let field = self.field();
        write!(f, "Field({})", field.name())
    }
}

#[derive(Facet, Clone)]
#[facet(opaque)]
pub(super) struct XurUnityMethod(pub(super) rt::Method);

impl XurUnityMethod {
    pub(super) fn new(method: &rt::Method) -> Self {
        Self(*method)
    }

    pub(super) fn method(&self) -> rt::Method {
        self.0
    }
}

impl std::fmt::Display for XurUnityMethod {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let method = self.method();
        write!(f, "Method({})", method.name())
    }
}

#[derive(Facet, Clone)]
#[facet(opaque)]
pub(super) struct XurUnityImage(pub(super) rt::Image);

impl XurUnityImage {
    pub(super) fn new(image: &rt::Image) -> Self {
        Self(*image)
    }

    pub(super) fn image(&self) -> rt::Image {
        self.0
    }
}

impl std::fmt::Display for XurUnityImage {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let image = self.image();
        write!(f, "Image({})", image.name())
    }
}

#[derive(Facet, Clone)]
#[facet(opaque)]
pub(super) struct XurVoidBlockHook(pub(super) &'static std::sync::atomic::AtomicBool);

impl std::fmt::Display for XurVoidBlockHook {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "VoidBlockHook(blocked={})",
            self.0.load(std::sync::atomic::Ordering::Relaxed)
        )
    }
}

#[derive(Facet, Clone, Copy)]
#[facet(opaque)]
pub(crate) struct XurUnityObject(pub(super) usize); // Object raw pointer

unsafe impl Send for XurUnityObject {}
unsafe impl Sync for XurUnityObject {}

impl XurUnityObject {
    pub(crate) fn from_obj(obj: rt::Object) -> Self {
        Self(obj.as_ptr() as usize)
    }

    pub(crate) fn obj(&self) -> rt::Object {
        // SAFETY: the address is null, one the runtime gave the script, or one
        // the script vouches is a live managed object.
        unsafe { rt::Object::from_ptr(self.0 as *mut c_void) }
    }
}

impl std::fmt::Display for XurUnityObject {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        if self.0 == 0 {
            write!(f, "Object(null)")
        } else {
            write!(f, "Object(0x{:x})", self.0)
        }
    }
}
