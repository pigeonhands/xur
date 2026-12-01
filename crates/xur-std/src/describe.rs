//! Descriptions of dynamic values xur-std returns, for signatures (see
//! [`xur_runtime::Dyn`]); the runtime's `desc` module has the generic ones.

use xur_runtime::{Describe, TypeDesc};

/// A record (`#{ name: .. }`) built at runtime.
pub(crate) struct Record;

impl Describe for Record {
    fn type_desc() -> TypeDesc {
        TypeDesc::Name("record")
    }
}
