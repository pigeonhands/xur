//! Where a command reads its program from.

use std::collections::HashMap;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use anyhow::{Context, Result};
use xur_span::{FileLoader, OverlayFileLoader, RealFileLoader, SourceFile, SourceMap};

/// The name a program read from standard input has in diagnostics. Its
/// imports are found from the working directory.
const STDIN_NAME: &str = "<stdin>";

/// The root file of a program: one on disk, or text read from standard
/// input.
#[derive(Debug, Clone)]
pub struct ProgramSource {
    path: PathBuf,
    /// The text, for a program that is not a file.
    text: Option<String>,
}

impl ProgramSource {
    /// What a command was given as its file: `-` is standard input, read
    /// here to its end; a directory is the `main.xur` in it; nothing is
    /// `main.xur` in the working directory.
    pub fn from_argument(file: Option<PathBuf>) -> Result<Self> {
        let (path, text) = match file {
            Some(file) if file.as_os_str() == "-" => {
                let mut text = String::new();
                std::io::stdin()
                    .read_to_string(&mut text)
                    .context("failed to read standard input")?;
                (PathBuf::from(STDIN_NAME), Some(text))
            }
            Some(file) if file.is_dir() => (file.join("main.xur"), None),
            Some(file) => (file, None),
            None => (PathBuf::from("main.xur"), None),
        };
        Ok(Self { path, text })
    }

    /// The root file's path. For standard input it names no file.
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// The path of the script, to tell the program in `std::argv`. `None`
    /// for standard input.
    pub fn script(&self) -> Option<String> {
        match self.text {
            Some(_) => None,
            None => Some(self.name()),
        }
    }

    /// How diagnostics name the root file.
    pub fn name(&self) -> String {
        self.path.display().to_string()
    }

    /// A loader that reads the root from where it is and every other file
    /// from disk.
    pub fn file_loader(&self) -> Box<dyn FileLoader> {
        match &self.text {
            Some(text) => {
                let root = HashMap::from([(self.path.clone(), text.clone())]);
                Box::new(OverlayFileLoader::new(root))
            }
            None => Box::new(RealFileLoader),
        }
    }

    /// Adds the root file alone to `source_map`.
    pub fn load(&self, source_map: &mut SourceMap) -> Result<Arc<SourceFile>> {
        let text = match &self.text {
            Some(text) => text.clone(),
            None => std::fs::read_to_string(&self.path)
                .with_context(|| format!("failed to read `{}`", self.path.display()))?,
        };
        Ok(source_map.add_file(self.name(), text))
    }
}
