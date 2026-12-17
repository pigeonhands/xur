//! `std::path`: path manipulation.

use std::path::{Path, PathBuf};

use xur_runtime::registry::RawSig;
use xur_runtime::{Registry, TypeDesc, XurStr};

pub(crate) fn register(registry: &Registry) {
    registry
        .module("std::path")
        .raw_function_sig(
            "join",
            RawSig::new()
                .rest("parts", TypeDesc::STR)
                .returns(TypeDesc::of::<String>()),
            |_cx, args| {
                if args.is_empty() {
                    return Ok(xur_runtime::Value::str(""));
                }
                let mut path = PathBuf::new();
                for arg in args {
                    match arg {
                        xur_runtime::Value::Str(s) => path.push(&**s),
                        other => {
                            return Err(xur_runtime::RuntimeError::new(format!(
                                "`path::join` takes strings, got {}",
                                other.kind()
                            )));
                        }
                    }
                }
                Ok(xur_runtime::Value::str(&path.to_string_lossy()))
            },
        )
        .named_function("parent", &["path"], |path: XurStr| -> Option<String> {
            Path::new(&*path)
                .parent()
                .map(|p| p.to_string_lossy().into_owned())
        })
        .named_function("file_name", &["path"], |path: XurStr| -> Option<String> {
            Path::new(&*path)
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
        })
        .named_function("stem", &["path"], |path: XurStr| -> Option<String> {
            Path::new(&*path)
                .file_stem()
                .map(|n| n.to_string_lossy().into_owned())
        })
        .named_function("extension", &["path"], |path: XurStr| -> Option<String> {
            Path::new(&*path)
                .extension()
                .map(|e| e.to_string_lossy().into_owned())
        })
        .named_function(
            "with_extension",
            &["path", "ext"],
            |path: XurStr, ext: XurStr| -> String {
                Path::new(&*path)
                    .with_extension(&*ext)
                    .to_string_lossy()
                    .into_owned()
            },
        )
        .named_function("is_absolute", &["path"], |path: XurStr| {
            Path::new(&*path).is_absolute()
        })
        .named_function("is_relative", &["path"], |path: XurStr| {
            Path::new(&*path).is_relative()
        })
        .named_function("components", &["path"], |path: XurStr| -> Vec<String> {
            Path::new(&*path)
                .components()
                .map(|c| c.as_os_str().to_string_lossy().into_owned())
                .collect()
        });
    #[cfg(feature = "fs")]
    register_fs(registry);
}

/// The functions that ask the filesystem about a path, rather than just
/// manipulating its text. They come with `std::fs`.
#[cfg(feature = "fs")]
fn register_fs(registry: &Registry) {
    registry
        .module("std::path")
        .named_function("is_dir", &["path"], |path: XurStr| {
            Path::new(&*path).is_dir()
        })
        .named_function("is_file", &["path"], |path: XurStr| {
            Path::new(&*path).is_file()
        })
        .named_function("exists", &["path"], |path: XurStr| {
            Path::new(&*path).exists()
        })
        .named_function(
            "absolute",
            &["path"],
            |path: XurStr| -> Result<String, crate::io::Error> {
                std::fs::canonicalize(&*path)
                    .map(|p| p.to_string_lossy().into_owned())
                    .map_err(Into::into)
            },
        );
}
