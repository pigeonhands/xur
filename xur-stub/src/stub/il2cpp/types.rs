//! The script-facing wrappers of Il2Cpp runtime values.

use std::ffi::c_void;
use std::sync::Arc;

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

/// A hook that can switch a method off, shared by the value's clones.
/// Dropping the last of them leaves it in place, as it is.
#[derive(Facet, Clone)]
#[facet(opaque)]
pub(super) struct XurVoidBlockHook(pub(super) Arc<rt::VoidBlockHook>);

impl std::fmt::Display for XurVoidBlockHook {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "VoidBlockHook(blocked={})", self.0.is_blocked())
    }
}

/// A script's `Object`: a managed object's address, and a strong handle that
/// keeps the object alive for as long as a script holds the value. The
/// collector doesn't scan script memory, so without the handle an object only
/// a script refers to could be collected under it. (It never moves objects,
/// so the address stays the object's.)
#[derive(Facet, Clone)]
#[facet(opaque)]
pub(crate) struct XurUnityObject {
    address: usize,
    /// Shared by the value's clones and freed with the last of them. `None`
    /// for null, and when no runtime has started to make a handle with.
    _keep_alive: Option<Arc<rt::GcHandle>>,
}

/// Two script objects are equal when they are the same object. The runtime
/// never moves an object, so its address says which it is.
impl PartialEq for XurUnityObject {
    fn eq(&self, other: &Self) -> bool {
        self.address == other.address
    }
}

impl XurUnityObject {
    /// The null object.
    pub(crate) const NULL: Self = Self {
        address: 0,
        _keep_alive: None,
    };

    /// `obj`, kept alive until the value and its clones are dropped.
    pub(crate) fn from_obj(obj: rt::Object) -> Self {
        let address = obj.as_ptr() as usize;
        let keep_alive = match rt::Il2Cpp::get().filter(|il2cpp| il2cpp.has_started()) {
            Some(il2cpp) if address != 0 => Some(Arc::new(rt::GcHandle::new(il2cpp, obj))),
            Some(_) | None => None,
        };
        Self {
            address,
            _keep_alive: keep_alive,
        }
    }

    /// The object at `address`, which the runtime gave a hook as an argument
    /// or a result, kept alive like [`from_obj`](Self::from_obj)'s.
    pub(crate) fn at(address: usize) -> Self {
        // SAFETY: the address is null or one the runtime passed as an object.
        Self::from_obj(unsafe { rt::Object::from_ptr(address as *mut c_void) })
    }

    pub(crate) fn address(&self) -> usize {
        self.address
    }

    pub(crate) fn is_null(&self) -> bool {
        self.address == 0
    }

    pub(crate) fn obj(&self) -> rt::Object {
        // SAFETY: the address is null or that of an object this value keeps
        // alive.
        unsafe { rt::Object::from_ptr(self.address as *mut c_void) }
    }
}

impl std::fmt::Display for XurUnityObject {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        if self.address == 0 {
            write!(f, "Object(null)")
        } else {
            write!(f, "Object(0x{:x})", self.address)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_object_value_keeps_its_address_through_clones() {
        // No runtime is loaded in a test, so there is no handle to make.
        let object = XurUnityObject::at(0x1000);
        let clone = object.clone();
        drop(object);
        assert_eq!(clone.address(), 0x1000);
        assert_eq!(clone.obj().as_ptr() as usize, 0x1000);
        assert!(!clone.is_null());
        assert!(XurUnityObject::NULL.is_null());
        assert_eq!(XurUnityObject::NULL.to_string(), "Object(null)");
    }

    #[test]
    fn two_object_values_are_equal_when_they_are_the_same_object() {
        let object = XurUnityObject::at(0x1000);
        assert!(object == XurUnityObject::at(0x1000));
        assert!(object != XurUnityObject::at(0x2000));
        assert!(object != XurUnityObject::NULL);
        assert!(XurUnityObject::NULL == XurUnityObject::at(0));
    }
}
