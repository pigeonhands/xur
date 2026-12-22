//! Whether the stub is running as a library loaded into a host process.
//!
//! The stub's start-up work (its log, its crash handler, its scripts) is for
//! a host the library was preloaded or injected into. A tool that links the
//! crate to document or check scripts has the same constructor in its own
//! executable, where none of that work is wanted.

/// Whether this code is in a shared library the process loaded, rather than
/// linked into the process's own executable. `true` where that can't be told.
pub(crate) fn loaded_as_a_library() -> bool {
    !in_the_executable(loaded_as_a_library as *const () as usize)
}

/// Whether `address` is in the image of the process's executable.
#[cfg(any(target_os = "linux", target_os = "android"))]
fn in_the_executable(address: usize) -> bool {
    use std::ffi::{c_int, c_void};

    struct Search {
        address: usize,
        found: bool,
    }

    /// Looks for the address in the first object listed, which is the
    /// executable, and stops the iteration there.
    unsafe extern "C" fn first_object(
        info: *mut libc::dl_phdr_info,
        _size: libc::size_t,
        data: *mut c_void,
    ) -> c_int {
        // SAFETY: `data` is the `Search` passed to `dl_iterate_phdr` below,
        // and `info` describes a loaded object for the callback's duration.
        let (search, info) = unsafe { (&mut *data.cast::<Search>(), &*info) };
        if !info.dlpi_phdr.is_null() {
            // SAFETY: the object has `dlpi_phnum` program headers at `dlpi_phdr`.
            let headers =
                unsafe { std::slice::from_raw_parts(info.dlpi_phdr, usize::from(info.dlpi_phnum)) };
            search.found = headers.iter().any(|header| {
                let start = (info.dlpi_addr as usize).wrapping_add(header.p_vaddr as usize);
                header.p_type == libc::PT_LOAD
                    && search.address >= start
                    && search.address - start < header.p_memsz as usize
            });
        }
        1
    }

    let mut search = Search {
        address,
        found: false,
    };
    // SAFETY: the callback reads only what it is given, and `search` outlives
    // the call.
    unsafe { libc::dl_iterate_phdr(Some(first_object), (&raw mut search).cast()) };
    search.found
}

/// Whether `address` is in the image of the process's executable: the file
/// the dynamic loader says it is in is the executable's.
#[cfg(all(unix, not(any(target_os = "linux", target_os = "android"))))]
fn in_the_executable(address: usize) -> bool {
    use std::ffi::{CStr, OsStr};
    use std::os::unix::ffi::OsStrExt;
    use std::path::Path;

    // SAFETY: `Dl_info` is plain data, which `dladdr` fills in.
    let mut info: libc::Dl_info = unsafe { std::mem::zeroed() };
    // SAFETY: `dladdr` only looks the address up.
    if unsafe { libc::dladdr(address as *const _, &mut info) } == 0 || info.dli_fname.is_null() {
        return false;
    }
    // SAFETY: `dli_fname` is a NUL-terminated path the loader keeps.
    let image = unsafe { CStr::from_ptr(info.dli_fname) };
    let image = Path::new(OsStr::from_bytes(image.to_bytes())).canonicalize();
    let executable = std::env::current_exe().and_then(|path| path.canonicalize());
    matches!((image, executable), (Ok(image), Ok(executable)) if image == executable)
}

/// Whether `address` is in the image of the process's executable: the module
/// it is in is the one the process was started from.
#[cfg(windows)]
fn in_the_executable(address: usize) -> bool {
    use std::ffi::c_void;

    const GET_MODULE_HANDLE_EX_FLAG_UNCHANGED_REFCOUNT: u32 = 0x2;
    const GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS: u32 = 0x4;

    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn GetModuleHandleW(module_name: *const u16) -> *mut c_void;
        fn GetModuleHandleExW(flags: u32, module_name: *const u16, module: *mut *mut c_void)
        -> i32;
    }

    let mut module = std::ptr::null_mut();
    // SAFETY: with `FROM_ADDRESS` the name is an address to look up, and the
    // module's reference count is left alone.
    let found = unsafe {
        GetModuleHandleExW(
            GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS | GET_MODULE_HANDLE_EX_FLAG_UNCHANGED_REFCOUNT,
            address as *const u16,
            &mut module,
        )
    };
    // SAFETY: a null name asks for the executable's own module.
    found != 0 && module == unsafe { GetModuleHandleW(std::ptr::null()) }
}

#[cfg(not(any(unix, windows)))]
fn in_the_executable(_address: usize) -> bool {
    false
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_test_binary_links_the_stub_into_its_own_executable() {
        assert!(!loaded_as_a_library());
    }

    #[cfg(unix)]
    #[test]
    fn an_address_in_another_library_is_not_in_the_executable() {
        assert!(in_the_executable(in_the_executable as *const () as usize));
        assert!(!in_the_executable(libc::getpid as *const () as usize));
    }
}
