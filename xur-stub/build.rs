fn main() {
    // Linux: give the cdylib a stable soname so a proxy's DT_NEEDED and the
    // injector resolve it as libxur_stub.so.
    #[cfg(target_os = "linux")]
    println!("cargo:rustc-cdylib-link-arg=-Wl,-soname,libxur_stub.so");
    // Windows needs nothing here: the cdylib is emitted as xur_stub.dll (from the
    // crate name), which is exactly the import target a PE proxy expects.
}
