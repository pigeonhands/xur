use md5::Md5;
use sha2::{Digest, Sha256};

use xur_runtime::{Registry, XurBytes, lock};

pub(crate) fn register(registry: &Registry) {
    // The data is only read, so borrow it (XurBytes) instead of cloning a Vec.
    registry
        .module("std::hash")
        .named_function("crc32", &["data"], |data: XurBytes| {
            crc32fast::hash(&lock(&data.0)) as i64
        })
        .named_function("sha256", &["data"], |data: XurBytes| {
            format!("{:x}", Sha256::digest(lock(&data.0).as_slice()))
        })
        .named_function("sha256_bytes", &["data"], |data: XurBytes| {
            Sha256::digest(lock(&data.0).as_slice()).to_vec()
        })
        .named_function("md5", &["data"], |data: XurBytes| {
            format!("{:x}", Md5::digest(lock(&data.0).as_slice()))
        });
}
