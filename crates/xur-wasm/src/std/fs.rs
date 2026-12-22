//! `std::fs` (and the filesystem half of `std::path`) over the in-memory
//! filesystem. Same names, arguments and errors as the native module, so
//! scripts run unchanged in the browser and on the command line.

use std::sync::{Arc, Mutex};

use facet::Facet;
use xur::runtime::{Registry, XurBytes, XurStr, lock};
use xur::std::io::Error as IoError;

use crate::vfs::{SharedFs, normalize};

/// An open file: a path, whether it is open for reading or for writing,
/// and how far into it we are.
#[derive(Facet, Clone)]
#[facet(opaque)]
pub struct File(Arc<Mutex<Handle>>);

struct Handle {
    fs: SharedFs,
    path: String,
    /// `create` opens a file for writing only and `open` for reading only,
    /// as they do on disk.
    writable: bool,
    /// Where the next read starts or the next write goes.
    pos: usize,
}

/// The error of using a file the way it was not opened for.
fn wrong_mode() -> IoError {
    IoError::from(std::io::Error::from(std::io::ErrorKind::PermissionDenied))
}

pub fn register(registry: &Registry, fs: &SharedFs) {
    let f = fs.clone();
    let mut module = registry.module("std::fs");
    module.named_function("read_to_string", &["path"], move |path: XurStr| {
        f.lock().read_to_string(&path).map_err(IoError::from)
    });
    let f = fs.clone();
    module.named_function("read", &["path"], move |path: XurStr| {
        f.lock().read(&path).map_err(IoError::from)
    });
    let f = fs.clone();
    module.named_function(
        "write_bytes",
        &["path", "data"],
        move |path: XurStr, data: XurBytes| {
            let data = lock(&data.0).clone();
            f.lock().write(&path, data).map_err(IoError::from)
        },
    );
    let f = fs.clone();
    module.named_function(
        "write",
        &["path", "contents"],
        move |path: XurStr, contents: XurStr| {
            f.lock()
                .write(&path, contents.as_bytes().to_vec())
                .map_err(IoError::from)
        },
    );
    let f = fs.clone();
    module.named_function(
        "append",
        &["path", "contents"],
        move |path: XurStr, contents: XurStr| {
            f.lock()
                .append(&path, contents.as_bytes())
                .map_err(IoError::from)
        },
    );
    let f = fs.clone();
    module.named_function("exists", &["path"], move |path: XurStr| {
        f.lock().exists(&path)
    });
    let f = fs.clone();
    module.named_function("remove", &["path"], move |path: XurStr| {
        f.lock().remove(&path).map_err(IoError::from)
    });
    let f = fs.clone();
    module.named_function("create_dir_all", &["path"], move |path: XurStr| {
        f.lock().create_dir_all(&path).map_err(IoError::from)
    });
    let f = fs.clone();
    module.named_function(
        "read_dir",
        &["path"],
        move |path: XurStr| -> Result<Vec<String>, IoError> {
            f.lock().read_dir(&path).map_err(IoError::from)
        },
    );

    let open_fs = fs.clone();
    let create_fs = fs.clone();
    module
        .ty::<File>()
        .named_function(
            "open",
            &["path"],
            move |path: XurStr| -> Result<File, IoError> {
                let path = normalize(&path);
                // Fail now, as the native `open` does, if it can't be read.
                open_fs.lock().read(&path).map_err(IoError::from)?;
                Ok(File::new(&open_fs, path, false))
            },
        )
        .named_function(
            "create",
            &["path"],
            move |path: XurStr| -> Result<File, IoError> {
                let path = normalize(&path);
                create_fs
                    .lock()
                    .write(&path, Vec::new())
                    .map_err(IoError::from)?;
                Ok(File::new(&create_fs, path, true))
            },
        )
        .method("read_to_string", |file: &File| -> Result<String, IoError> {
            let mut handle = lock(&file.0);
            if handle.writable {
                return Err(wrong_mode());
            }
            let data = handle.fs.lock().read(&handle.path)?;
            let rest = data.get(handle.pos..).unwrap_or_default();
            let text = String::from_utf8(rest.to_vec()).map_err(|_| IoError::InvalidInput)?;
            handle.pos = data.len();
            Ok(text)
        })
        .named_method(
            "write",
            &["contents"],
            |file: &File, contents: XurStr| -> Result<(), IoError> {
                let mut handle = lock(&file.0);
                if !handle.writable {
                    return Err(wrong_mode());
                }
                // At the handle's position, over what is there: the file
                // may have been written through another handle since.
                let mut data = handle.fs.lock().read(&handle.path).unwrap_or_default();
                let end = handle.pos + contents.len();
                if data.len() < end {
                    data.resize(end, 0);
                }
                data[handle.pos..end].copy_from_slice(contents.as_bytes());
                handle.fs.lock().write(&handle.path, data)?;
                handle.pos = end;
                Ok(())
            },
        );

    register_path(registry, fs);
}

impl File {
    fn new(fs: &SharedFs, path: String, writable: bool) -> Self {
        Self(Arc::new(Mutex::new(Handle {
            fs: fs.clone(),
            path,
            writable,
            pos: 0,
        })))
    }
}

/// The `std::path` functions that ask the filesystem about a path.
fn register_path(registry: &Registry, fs: &SharedFs) {
    let mut module = registry.module("std::path");
    let f = fs.clone();
    module.named_function("is_dir", &["path"], move |path: XurStr| {
        f.lock().is_dir(&path)
    });
    let f = fs.clone();
    module.named_function("is_file", &["path"], move |path: XurStr| {
        f.lock().is_file(&path)
    });
    let f = fs.clone();
    module.named_function("exists", &["path"], move |path: XurStr| {
        f.lock().exists(&path)
    });
    let f = fs.clone();
    module.named_function(
        "absolute",
        &["path"],
        move |path: XurStr| -> Result<String, IoError> {
            let path = normalize(&path);
            if f.lock().exists(&path) {
                Ok(path)
            } else {
                Err(IoError::NotFound)
            }
        },
    );
}
