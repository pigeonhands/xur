//! Where source files come from: the disk, memory, or both.

use std::collections::{BTreeSet, HashMap};
use std::io;
use std::path::{Path, PathBuf};

/// An entry of a directory, as [`FileLoader::read_dir`] lists it.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct DirEntry {
    /// The entry's name within its directory, without the directory's path.
    pub name: String,
    pub is_dir: bool,
}

/// Reads source files and answers what exists; abstracted so tests can
/// supply files from memory and hosts without a disk their own.
///
/// Everything that loads modules asks the loader, never the real file
/// system, so the same program loads the same way from any source.
pub trait FileLoader: Send + Sync {
    fn read_file(&self, path: &Path) -> io::Result<String>;

    /// Whether `path` names a file. By default, whether it can be read.
    fn is_file(&self, path: &Path) -> bool {
        self.read_file(path).is_ok()
    }

    /// Whether `path` names a directory. By default no path does: a loader
    /// that only serves single files has no directories.
    fn is_dir(&self, path: &Path) -> bool {
        let _ = path;
        false
    }

    /// The entries directly in the directory `path`, sorted by name. By
    /// default directories cannot be listed.
    fn read_dir(&self, path: &Path) -> io::Result<Vec<DirEntry>> {
        Err(io::Error::new(
            io::ErrorKind::Unsupported,
            format!("{}: this loader cannot list directories", path.display()),
        ))
    }
}

/// Reads files from disk. Relative paths are relative to the working
/// directory, which the empty path names.
#[derive(Debug, Clone, Copy, Default)]
pub struct RealFileLoader;

/// `path`, or `.` for the empty path: a file in the working directory has
/// the empty path as its parent, which the file system does not accept.
fn directory_on_disk(path: &Path) -> &Path {
    if path.as_os_str().is_empty() {
        Path::new(".")
    } else {
        path
    }
}

impl FileLoader for RealFileLoader {
    fn read_file(&self, path: &Path) -> io::Result<String> {
        std::fs::read_to_string(path)
    }

    fn is_file(&self, path: &Path) -> bool {
        path.is_file()
    }

    fn is_dir(&self, path: &Path) -> bool {
        directory_on_disk(path).is_dir()
    }

    fn read_dir(&self, path: &Path) -> io::Result<Vec<DirEntry>> {
        let mut entries = Vec::new();
        for entry in std::fs::read_dir(directory_on_disk(path))? {
            let entry = entry?;
            entries.push(DirEntry {
                name: entry.file_name().to_string_lossy().into_owned(),
                // Follows links, as `is_dir` does.
                is_dir: entry.path().is_dir(),
            });
        }
        entries.sort();
        Ok(entries)
    }
}

/// Serves files from memory, for tests and for embedding scripts that
/// aren't on disk. A directory exists if a file is somewhere inside it.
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

    fn is_file(&self, path: &Path) -> bool {
        self.files.contains_key(path)
    }

    fn is_dir(&self, path: &Path) -> bool {
        is_dir_of(self.files.keys(), path)
    }

    fn read_dir(&self, path: &Path) -> io::Result<Vec<DirEntry>> {
        if !self.is_dir(path) {
            return Err(io::Error::new(
                io::ErrorKind::NotFound,
                "directory not found",
            ));
        }
        let mut entries = BTreeSet::new();
        entries.extend(entries_in(self.files.keys(), path));
        Ok(entries.into_iter().collect())
    }
}

/// Reads from in-memory overrides first, then falls back to disk. A
/// directory is one on disk or one an override is inside.
#[derive(Debug)]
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

    fn is_file(&self, path: &Path) -> bool {
        self.overrides.contains_key(path) || RealFileLoader.is_file(path)
    }

    fn is_dir(&self, path: &Path) -> bool {
        is_dir_of(self.overrides.keys(), path) || RealFileLoader.is_dir(path)
    }

    fn read_dir(&self, path: &Path) -> io::Result<Vec<DirEntry>> {
        let mut entries = BTreeSet::new();
        let on_disk = RealFileLoader.read_dir(path);
        if !is_dir_of(self.overrides.keys(), path) {
            return on_disk;
        }
        // An override shadows the disk entry of the same name.
        let overrides: Vec<_> = entries_in(self.overrides.keys(), path).collect();
        entries.extend(
            on_disk
                .unwrap_or_default()
                .into_iter()
                .filter(|entry| overrides.iter().all(|over| over.name != entry.name)),
        );
        entries.extend(overrides);
        Ok(entries.into_iter().collect())
    }
}

/// Whether one of `files` is somewhere inside the directory `dir`.
fn is_dir_of<'a>(mut files: impl Iterator<Item = &'a PathBuf>, dir: &Path) -> bool {
    files.any(|file| file != dir && file.starts_with(dir))
}

/// The entries directly in `dir`, given every file path: the files in it
/// and the directories that lead to deeper files. May repeat a directory.
fn entries_in<'a>(
    files: impl Iterator<Item = &'a PathBuf> + 'a,
    dir: &'a Path,
) -> impl Iterator<Item = DirEntry> + 'a {
    files.filter_map(move |file| {
        let mut rest = file.strip_prefix(dir).ok()?.components();
        let name = rest.next()?.as_os_str().to_string_lossy().into_owned();
        Some(DirEntry {
            name,
            is_dir: rest.next().is_some(),
        })
    })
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

    fn entry(name: &str, is_dir: bool) -> DirEntry {
        DirEntry {
            name: name.to_owned(),
            is_dir,
        }
    }

    #[test]
    fn memory_loader_answers_probes_from_its_files() {
        let loader = MemoryFileLoader::new([
            ("src/main.xur", ""),
            ("src/lib/math.xur", ""),
            ("src/lib/deep/x.xur", ""),
            ("src/library.xur", ""),
        ]);
        assert!(loader.is_file(Path::new("src/main.xur")));
        assert!(!loader.is_file(Path::new("src/lib")));
        assert!(loader.is_dir(Path::new("src/lib")));
        assert!(loader.is_dir(Path::new("src")));
        // A name that merely starts the same is not inside the directory.
        assert!(!loader.is_dir(Path::new("src/li")));
        assert!(!loader.is_dir(Path::new("src/main.xur")));
        assert_eq!(
            loader.read_dir(Path::new("src")).unwrap(),
            [
                entry("lib", true),
                entry("library.xur", false),
                entry("main.xur", false),
            ]
        );
        assert_eq!(
            loader.read_dir(Path::new("src/lib")).unwrap(),
            [entry("deep", true), entry("math.xur", false)]
        );
        assert!(loader.read_dir(Path::new("nowhere")).is_err());
    }

    #[test]
    fn real_and_overlay_loaders_list_directories() {
        let dir = std::env::temp_dir().join(format!("xur-span-loader-{}", std::process::id()));
        std::fs::create_dir_all(dir.join("sub")).unwrap();
        std::fs::write(dir.join("on_disk.xur"), "disk").unwrap();
        std::fs::write(dir.join("both.xur"), "disk").unwrap();

        assert!(RealFileLoader.is_dir(&dir));
        assert!(RealFileLoader.is_file(&dir.join("on_disk.xur")));
        assert!(!RealFileLoader.is_file(&dir.join("sub")));
        assert_eq!(
            RealFileLoader.read_dir(&dir).unwrap(),
            [
                entry("both.xur", false),
                entry("on_disk.xur", false),
                entry("sub", true),
            ]
        );

        let overlay = OverlayFileLoader::new(HashMap::from([
            (dir.join("both.xur"), "memory".to_owned()),
            (dir.join("unsaved.xur"), "memory".to_owned()),
            (dir.join("new/inner.xur"), "memory".to_owned()),
        ]));
        assert!(overlay.is_file(&dir.join("unsaved.xur")));
        assert!(overlay.is_file(&dir.join("on_disk.xur")));
        assert!(overlay.is_dir(&dir.join("new")));
        assert!(overlay.is_dir(&dir.join("sub")));
        assert_eq!(overlay.read_file(&dir.join("both.xur")).unwrap(), "memory");
        assert_eq!(
            overlay.read_dir(&dir).unwrap(),
            [
                entry("both.xur", false),
                entry("new", true),
                entry("on_disk.xur", false),
                entry("sub", true),
                entry("unsaved.xur", false),
            ]
        );
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn the_empty_path_is_the_working_directory() {
        assert!(RealFileLoader.is_dir(Path::new("")));
        assert!(!RealFileLoader.is_file(Path::new("")));
        assert_eq!(
            RealFileLoader.read_dir(Path::new("")).unwrap(),
            RealFileLoader.read_dir(Path::new(".")).unwrap()
        );
        let overlay = OverlayFileLoader::new(HashMap::from([(
            PathBuf::from("unsaved.xur"),
            String::new(),
        )]));
        assert!(overlay.is_dir(Path::new("")));
        assert!(
            overlay
                .read_dir(Path::new(""))
                .unwrap()
                .contains(&entry("unsaved.xur", false))
        );
        let memory = MemoryFileLoader::new([("main.xur", "")]);
        assert!(memory.is_dir(Path::new("")));
        assert_eq!(
            memory.read_dir(Path::new("")).unwrap(),
            [entry("main.xur", false)]
        );
    }

    #[test]
    fn a_loader_of_single_files_has_no_directories_by_default() {
        struct OneFile;
        impl FileLoader for OneFile {
            fn read_file(&self, path: &Path) -> io::Result<String> {
                if path == Path::new("only.xur") {
                    Ok(String::new())
                } else {
                    Err(io::Error::new(io::ErrorKind::NotFound, "file not found"))
                }
            }
        }
        assert!(OneFile.is_file(Path::new("only.xur")));
        assert!(!OneFile.is_file(Path::new("other.xur")));
        assert!(!OneFile.is_dir(Path::new(".")));
        assert!(OneFile.read_dir(Path::new(".")).is_err());
    }
}
