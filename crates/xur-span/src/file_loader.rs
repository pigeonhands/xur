//! Where source files come from: the disk, memory, or both.

use std::collections::HashMap;
use std::io;
use std::path::{Path, PathBuf};

/// Reads source files; abstracted so tests can supply files from memory
/// (rustc's `FileLoader`).
pub trait FileLoader: Send + Sync {
    fn read_file(&self, path: &Path) -> io::Result<String>;
}

/// Reads files from disk.
pub struct RealFileLoader;

impl FileLoader for RealFileLoader {
    fn read_file(&self, path: &Path) -> io::Result<String> {
        std::fs::read_to_string(path)
    }
}

/// Serves files from memory, for tests and for embedding scripts that
/// aren't on disk.
#[derive(Debug, Default)]
pub struct MemoryFileLoader {
    files: HashMap<PathBuf, String>,
}

impl MemoryFileLoader {
    pub fn new<'a>(files: impl IntoIterator<Item = (&'a str, &'a str)>) -> Self {
        Self {
            files: files
                .into_iter()
                .map(|(path, src)| (PathBuf::from(path), src.to_owned()))
                .collect(),
        }
    }
}

impl FileLoader for MemoryFileLoader {
    fn read_file(&self, path: &Path) -> io::Result<String> {
        self.files
            .get(path)
            .cloned()
            .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "file not found"))
    }
}

/// Reads from in-memory overrides first, then falls back to disk.
pub struct OverlayFileLoader {
    overrides: HashMap<PathBuf, String>,
}

impl OverlayFileLoader {
    pub fn new(overrides: HashMap<PathBuf, String>) -> Self {
        Self { overrides }
    }
}

impl FileLoader for OverlayFileLoader {
    fn read_file(&self, path: &Path) -> io::Result<String> {
        if let Some(src) = self.overrides.get(path) {
            return Ok(src.clone());
        }
        RealFileLoader.read_file(path)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn overlay_loader_prefers_memory() {
        let path = PathBuf::from("/nonexistent/test.xur");
        let mut overrides = HashMap::new();
        overrides.insert(path.clone(), "memory content".into());
        let loader = OverlayFileLoader::new(overrides);

        assert_eq!(loader.read_file(&path).unwrap(), "memory content");
        assert!(
            loader
                .read_file(Path::new("/nonexistent/other.xur"))
                .is_err()
        );
    }
}
