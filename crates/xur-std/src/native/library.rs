//! Finding loaded libraries and symbols without opening anything.

use std::os::raw::c_void;

use facet::Facet;
use xur_runtime::convert::ConvertCx;
use xur_runtime::marshal::FromValue;
use xur_runtime::registry::ModuleBuilder;
use xur_runtime::{
    ForeignPtr, OptionalArg, Res, RunResult, RuntimeError, TypeDesc, Value, XurPtr, XurStr,
};

use super::{Lib, ffi};

/// A code or data address given by a script: an integer, or a `ptr`.
pub struct Address(pub usize);

impl FromValue for Address {
    fn type_desc() -> TypeDesc {
        TypeDesc::union([TypeDesc::INT, TypeDesc::PTR])
    }
    fn from_value(_cx: &dyn ConvertCx, value: &Value) -> RunResult<Self> {
        let address = match value {
            Value::Ptr(address) => usize::try_from(address.address).ok(),
            Value::Int(address) => address.to_usize(),
            Value::ForeignPtr(_) => return Err(ForeignPtr::not_here()),
            _ => return Err(RuntimeError::new("expected an address (an int or a ptr)")),
        };
        address
            .map(Address)
            .ok_or_else(|| RuntimeError::new("the address does not fit a pointer"))
    }
}

/// A loaded library's file and where its image is.
#[derive(Facet, Clone)]
pub struct ModuleInfo {
    /// The library's file; for the main program, its executable.
    pub path: String,
    /// The address the image is loaded at.
    pub base: u64,
    /// How many bytes from `base` the image spans.
    pub size: u64,
}

impl ModuleInfo {
    /// The module as the native crate describes it.
    fn to_native(&self) -> ffi::ModuleInfo {
        ffi::ModuleInfo {
            path: self.path.clone().into(),
            base: self.base as usize,
            size: self.size as usize,
        }
    }
}

/// `result` with its modules as scripts see them and its error as text.
fn module_list(result: ffi::Result<Vec<ffi::ModuleInfo>>) -> Result<Vec<ModuleInfo>, String> {
    result
        .map(|modules| modules.into_iter().map(ModuleInfo::from).collect())
        .map_err(|error| error.to_string())
}

impl From<ffi::ModuleInfo> for ModuleInfo {
    fn from(info: ffi::ModuleInfo) -> Self {
        ModuleInfo {
            path: info.path.to_string_lossy().into_owned(),
            base: info.base as u64,
            size: info.size as u64,
        }
    }
}

pub(super) fn register(native: &mut ModuleBuilder<'_>) {
    native
        .ty::<ModuleInfo>()
        // The module named `name` (matched loosely): a loaded library, else
        // an image mapped into the process that the loader does not list.
        .named_function(
            "find",
            &["name"],
            |name: XurStr| -> Result<ModuleInfo, String> {
                ffi::ModuleInfo::find(&*name)
                    .map(ModuleInfo::from)
                    .map_err(|error| error.to_string())
            },
        )
        .function("main_program", || -> Result<ModuleInfo, String> {
            ffi::ModuleInfo::main_program()
                .map(ModuleInfo::from)
                .map_err(|error| error.to_string())
        })
        // The file's name, without its directory.
        .method("file_name", |info: &ModuleInfo| -> Option<String> {
            info.to_native()
                .file_name()
                .map(|name| name.to_string_lossy().into_owned())
        })
        // Whether `address` falls inside the module's image.
        .named_method(
            "contains",
            &["address"],
            |info: &ModuleInfo, address: Address| -> bool { info.to_native().contains(address.0) },
        );
    native
        // The address of `name` in the loaded library `module` (matched
        // loosely: `libc` finds `libc.so.6`), or in any loaded library.
        .named_function(
            "find_symbol",
            &["name", "module"],
            |name: XurStr, module: OptionalArg<XurStr>| -> Res<XurPtr> {
                Res(ffi::Library::find_symbol(module.0.as_deref(), &*name)
                    .map(|pointer| XurPtr(pointer.as_ptr() as usize as u64))
                    .map_err(|error| error.to_string()))
            },
        )
        .function("loaded_libraries", || -> Result<Vec<ModuleInfo>, String> {
            module_list(ffi::Library::list_loaded())
        })
        // Every image mapped into the process, the ones the loader does not
        // list included.
        .function("mapped_libraries", || -> Result<Vec<ModuleInfo>, String> {
            module_list(ffi::Library::list_mapped())
        })
        // The mapped image named `name` (matched loosely), loaded or not.
        .named_function(
            "find_mapped",
            &["name"],
            |name: XurStr| -> Result<ModuleInfo, String> {
                ffi::Library::find_mapped(&*name)
                    .map(ModuleInfo::from)
                    .map_err(|error| error.to_string())
            },
        )
        // The already loaded library named `name`, matched loosely (`libc`
        // finds `libc.so.6`).
        .named_function("find", &["name"], |name: XurStr| -> Result<Lib, String> {
            ffi::Library::find(&*name)
                .map(Lib)
                .map_err(|error| error.to_string())
        })
        // The loaded library `info` describes.
        .named_function(
            "from_info",
            &["info"],
            |info: ModuleInfo| -> Result<Lib, String> {
                ffi::Library::from_info(&info.to_native())
                    .map(Lib)
                    .map_err(|error| error.to_string())
            },
        )
        // The loaded library whose image holds `address`.
        .named_function(
            "containing",
            &["address"],
            |address: Address| -> Result<Lib, String> {
                ffi::Library::containing(address.0 as *const c_void)
                    .map(Lib)
                    .map_err(|error| error.to_string())
            },
        )
        // The OS error code (`errno`, `GetLastError()`) of this thread's
        // last call to a function built with `capture_os_error`.
        .function("last_os_error", || -> i64 {
            i64::from(ffi::last_os_error())
        });
}

pub(super) fn register_library_methods(native: &mut ModuleBuilder<'_>) {
    native
        .ty_existing::<Lib>()
        // The OS handle of the library: what `dlopen` returns, or the
        // `HMODULE`.
        .method("handle", |library: &Lib| -> XurPtr {
            XurPtr(library.0.handle().0.as_ptr() as usize as u64)
        })
        .method("info", |library: &Lib| -> Result<ModuleInfo, String> {
            library
                .0
                .info()
                .map(ModuleInfo::from)
                .map_err(|error| error.to_string())
        })
        // Keeps the library loaded for the rest of the process, for symbols
        // that stay in use with no `Library` value around.
        .method("leak", |library: &Lib| {
            library.0.clone().leak();
        });
}
