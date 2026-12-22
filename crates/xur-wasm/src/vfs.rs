//! An in-memory filesystem: what `std::fs` and imports see in the browser.
//!
//! Paths are absolute and `/`-separated; relative paths are resolved
//! against `/`. Directories exist when created with `create_dir_all` or
//! when a file lives under them. Every change a program makes is recorded
//! so the page can persist it (e.g. to IndexedDB).

use std::collections::{BTreeMap, BTreeSet};
use std::io;
use std::path::Path;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use serde::Serialize;
use xur::span::{DirEntry, FileLoader};

/// A filesystem shared by the session, the running program and its loader.
#[derive(Clone, Default)]
pub struct SharedFs(Arc<Mutex<MemFs>>);

impl SharedFs {
    pub fn lock(&self) -> MutexGuard<'_, MemFs> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

/// What happened to a file during a run.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum ChangeKind {
    Written,
    Removed,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Change {
    pub path: String,
    pub kind: ChangeKind,
}

#[derive(Default)]
pub struct MemFs {
    files: BTreeMap<String, Vec<u8>>,
    /// Directories created explicitly (others are implied by their files).
    dirs: BTreeSet<String>,
    /// Changes since the last `take_changes`, by path.
    changes: BTreeMap<String, ChangeKind>,
}

/// Resolves `path` against `/`, folding `.` and `..` (which stops at the
/// root). The result starts with `/` and has no trailing `/` (except `/`).
pub fn normalize(path: &str) -> String {
    let mut parts: Vec<&str> = Vec::new();
    for part in path.split(['/', '\\']) {
        match part {
            "" | "." => {}
            ".." => {
                parts.pop();
            }
            part => parts.push(part),
        }
    }
    format!("/{}", parts.join("/"))
}

fn parent(path: &str) -> Option<&str> {
    match path.rfind('/') {
        Some(0) if path.len() > 1 => Some("/"),
        Some(0) | None => None,
        Some(i) => Some(&path[..i]),
    }
}

fn not_found(path: &str) -> io::Error {
    io::Error::new(io::ErrorKind::NotFound, format!("{path}: not found"))
}

impl MemFs {
    // ── Used by the page, not recorded as changes ──────────────────

    /// Adds or replaces a file, e.g. one the user uploaded.
    pub fn put(&mut self, path: &str, data: Vec<u8>) {
        self.files.insert(normalize(path), data);
    }

    /// Removes a file or an (implied or explicit) directory and everything
    /// under it.
    pub fn delete(&mut self, path: &str) {
        let path = normalize(path);
        let prefix = format!("{}/", path.trim_end_matches('/'));
        self.files
            .retain(|p, _| *p != path && !p.starts_with(&prefix));
        self.dirs.retain(|p| *p != path && !p.starts_with(&prefix));
    }

    /// Removes everything.
    pub fn clear(&mut self) {
        self.files.clear();
        self.dirs.clear();
        self.changes.clear();
    }

    /// Every file path, sorted.
    pub fn paths(&self) -> impl Iterator<Item = &str> {
        self.files.keys().map(String::as_str)
    }

    /// The changes made since the last call, sorted by path.
    pub fn take_changes(&mut self) -> Vec<Change> {
        std::mem::take(&mut self.changes)
            .into_iter()
            .map(|(path, kind)| Change { path, kind })
            .collect()
    }

    // ── std::fs ────────────────────────────────────────────────────

    pub fn read(&self, path: &str) -> io::Result<Vec<u8>> {
        let path = normalize(path);
        if let Some(data) = self.files.get(&path) {
            return Ok(data.clone());
        }
        if self.is_dir(&path) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                format!("{path}: is a directory"),
            ));
        }
        Err(not_found(&path))
    }

    pub fn read_to_string(&self, path: &str) -> io::Result<String> {
        String::from_utf8(self.read(path)?).map_err(|_| {
            io::Error::new(
                io::ErrorKind::InvalidData,
                format!("{}: not valid UTF-8", normalize(path)),
            )
        })
    }

    /// Creates or truncates `path` with `data`. Like the native filesystem,
    /// the parent directory must exist.
    pub fn write(&mut self, path: &str, data: Vec<u8>) -> io::Result<()> {
        let path = self.writable(path)?;
        self.files.insert(path.clone(), data);
        self.changes.insert(path, ChangeKind::Written);
        Ok(())
    }

    pub fn append(&mut self, path: &str, data: &[u8]) -> io::Result<()> {
        let path = self.writable(path)?;
        self.files.entry(path.clone()).or_default().extend(data);
        self.changes.insert(path, ChangeKind::Written);
        Ok(())
    }

    pub fn exists(&self, path: &str) -> bool {
        let path = normalize(path);
        self.files.contains_key(&path) || self.is_dir(&path)
    }

    pub fn is_file(&self, path: &str) -> bool {
        self.files.contains_key(&normalize(path))
    }

    pub fn is_dir(&self, path: &str) -> bool {
        let path = normalize(path);
        if path == "/" || self.dirs.contains(&path) {
            return true;
        }
        let prefix = format!("{path}/");
        self.files.keys().any(|p| p.starts_with(&prefix))
            || self.dirs.iter().any(|p| p.starts_with(&prefix))
    }

    pub fn remove(&mut self, path: &str) -> io::Result<()> {
        let path = normalize(path);
        if self.files.remove(&path).is_none() {
            return Err(not_found(&path));
        }
        self.changes.insert(path, ChangeKind::Removed);
        Ok(())
    }

    pub fn create_dir_all(&mut self, path: &str) -> io::Result<()> {
        let path = normalize(path);
        if self.files.contains_key(&path) {
            return Err(io::Error::new(
                io::ErrorKind::AlreadyExists,
                format!("{path}: a file is in the way"),
            ));
        }
        if path != "/" {
            self.dirs.insert(path);
        }
        Ok(())
    }

    /// The names of the entries directly in `path`, sorted.
    pub fn read_dir(&self, path: &str) -> io::Result<Vec<String>> {
        let path = normalize(path);
        if !self.is_dir(&path) {
            return Err(not_found(&path));
        }
        let prefix = if path == "/" {
            "/".to_owned()
        } else {
            format!("{path}/")
        };
        let names: BTreeSet<String> = self
            .files
            .keys()
            .chain(self.dirs.iter())
            .filter_map(|p| p.strip_prefix(&prefix))
            .filter_map(|rest| rest.split('/').next())
            .filter(|name| !name.is_empty())
            .map(str::to_owned)
            .collect();
        Ok(names.into_iter().collect())
    }

    /// Normalises `path` and checks it can be written: it isn't a
    /// directory and its parent is one.
    fn writable(&self, path: &str) -> io::Result<String> {
        let path = normalize(path);
        if path == "/" || self.dirs.contains(&path) || self.is_dir(&path) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                format!("{path}: is a directory"),
            ));
        }
        match parent(&path) {
            Some(dir) if self.is_dir(dir) => Ok(path),
            _ => Err(xur::std::io::missing_directory(
                parent(&path).unwrap_or("/"),
            )),
        }
    }
}

/// Lets the compiler load (and `std::import`) modules from the filesystem.
impl FileLoader for SharedFs {
    fn read_file(&self, path: &Path) -> io::Result<String> {
        self.lock().read_to_string(&path.to_string_lossy())
    }

    fn is_file(&self, path: &Path) -> bool {
        self.lock().is_file(&path.to_string_lossy())
    }

    fn is_dir(&self, path: &Path) -> bool {
        self.lock().is_dir(&path.to_string_lossy())
    }

    fn read_dir(&self, path: &Path) -> io::Result<Vec<DirEntry>> {
        let fs = self.lock();
        let dir = normalize(&path.to_string_lossy());
        let names = fs.read_dir(&dir)?;
        Ok(names
            .into_iter()
            .map(|name| {
                let is_dir = fs.is_dir(&format!("{dir}/{name}"));
                DirEntry { name, is_dir }
            })
            .collect())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normalizes_paths() {
        assert_eq!(normalize("a/b"), "/a/b");
        assert_eq!(normalize("/a/./b/"), "/a/b");
        assert_eq!(normalize("/a/../../b"), "/b");
        assert_eq!(normalize(""), "/");
        assert_eq!(normalize("a\\b"), "/a/b");
    }

    #[test]
    fn write_needs_an_existing_parent() {
        let mut fs = MemFs::default();
        assert_eq!(
            fs.write("/out/x.bin", vec![1]).unwrap_err().kind(),
            io::ErrorKind::NotFound
        );
        fs.create_dir_all("out").unwrap();
        fs.write("out/x.bin", vec![1, 2]).unwrap();
        assert_eq!(fs.read("/out/x.bin").unwrap(), [1, 2]);
        // Directories are implied by files under them.
        fs.put("/samples/a.exe", vec![0x4d, 0x5a]);
        fs.write("/samples/b.bin", vec![]).unwrap();
    }

    #[test]
    fn records_changes_but_not_puts() {
        let mut fs = MemFs::default();
        fs.put("/a.txt", b"hi".to_vec());
        fs.append("/a.txt", b"!").unwrap();
        fs.write("/b.txt", b"b".to_vec()).unwrap();
        fs.remove("/b.txt").unwrap();
        assert_eq!(fs.read_to_string("a.txt").unwrap(), "hi!");
        assert_eq!(
            fs.take_changes(),
            [
                Change {
                    path: "/a.txt".into(),
                    kind: ChangeKind::Written
                },
                Change {
                    path: "/b.txt".into(),
                    kind: ChangeKind::Removed
                },
            ]
        );
        assert!(fs.take_changes().is_empty());
    }

    #[test]
    fn lists_directories() {
        let mut fs = MemFs::default();
        fs.put("/main.xur", vec![]);
        fs.put("/samples/a.exe", vec![]);
        fs.put("/samples/deep/b.bin", vec![]);
        fs.create_dir_all("/empty").unwrap();
        assert_eq!(fs.read_dir("/").unwrap(), ["empty", "main.xur", "samples"]);
        assert_eq!(fs.read_dir("samples").unwrap(), ["a.exe", "deep"]);
        assert!(fs.is_dir("/samples/deep") && fs.is_dir("/empty"));
        assert!(fs.is_file("/main.xur") && !fs.is_file("/samples"));
        assert_eq!(
            fs.read_dir("/nope").unwrap_err().kind(),
            io::ErrorKind::NotFound
        );
    }

    #[test]
    fn the_loader_probes_the_shared_filesystem() {
        let fs = SharedFs::default();
        fs.lock().put("/main.xur", vec![]);
        fs.lock().put("/plugins/first/lib.xur", vec![]);
        fs.lock().create_dir_all("/empty").unwrap();
        let loader: &dyn FileLoader = &fs;
        assert!(loader.is_file(Path::new("/main.xur")));
        assert!(!loader.is_file(Path::new("/plugins")));
        assert!(loader.is_dir(Path::new("plugins/first")));
        assert!(!loader.is_dir(Path::new("/main.xur")));
        let entry = |name: &str, is_dir| DirEntry {
            name: name.to_owned(),
            is_dir,
        };
        assert_eq!(
            loader.read_dir(Path::new("/")).unwrap(),
            [
                entry("empty", true),
                entry("main.xur", false),
                entry("plugins", true)
            ]
        );
        assert_eq!(
            loader.read_dir(Path::new("plugins/first")).unwrap(),
            [entry("lib.xur", false)]
        );
        assert!(loader.read_dir(Path::new("/nope")).is_err());
    }

    #[test]
    fn delete_removes_a_tree() {
        let mut fs = MemFs::default();
        fs.put("/s/a", vec![]);
        fs.put("/s/b/c", vec![]);
        fs.put("/sx", vec![]);
        fs.delete("/s");
        assert_eq!(fs.paths().collect::<Vec<_>>(), ["/sx"]);
    }

    #[test]
    fn read_errors() {
        let mut fs = MemFs::default();
        fs.put("/d/f", vec![0xff]);
        assert_eq!(
            fs.read("/d").unwrap_err().kind(),
            io::ErrorKind::InvalidInput
        );
        assert_eq!(
            fs.read_to_string("/d/f").unwrap_err().kind(),
            io::ErrorKind::InvalidData
        );
        assert_eq!(fs.read("/x").unwrap_err().kind(), io::ErrorKind::NotFound);
    }
}
