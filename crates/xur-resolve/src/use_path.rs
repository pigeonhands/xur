//! Which script file a `use` path names.
//!
//! A `use` written after `::`, `self::` or `super::` loads a script file:
//!
//! | Written | Starts at |
//! |---|---|
//! | `use ::a;` | the project root: the directory of the script the program was started from |
//! | `use self::a;` | the directory of the file the `use` is in |
//! | `use super::a;` | the parent of that directory; each further `super::` goes one higher |
//!
//! From there every segment is looked for in the directory reached so far:
//! the file `segment.xur` if there is one, and the path's file part ends
//! there; else the directory `segment`, which is entered. A path that ends
//! at a directory names the `lib.xur` inside it, and so does one whose next
//! segment is neither a file nor a directory there. Whatever follows the
//! file names an item in it.
//!
//! ```text
//! use ::net::http::get;   // <root>/net/http.xur, item `get`
//!                         // (if <root>/net.xur existed: that file, item `http::get`)
//! use ::sts2::map;        // <root>/sts2/map.xur, else <root>/sts2/map/lib.xur
//! ```
//!
//! The file found is the one `std::import` of the same path loads, so both
//! give the same module. Everything is asked of the program's
//! [`FileLoader`], never of the disk directly.
//!
//! [`locate`] is that rule; [`candidates`] lists what could be written
//! next, for completion.

use std::path::{Path, PathBuf};

use xur_ast::{FileBase, UseBase, UseTree};
use xur_parser::{Lexer, TokenKind};
use xur_span::{DirEntry, FileLoader};

use crate::loader::normalize;

/// The extension of a script file.
const EXTENSION: &str = "xur";
/// The file a directory is loaded as.
const DIRECTORY_MODULE: &str = "lib.xur";

/// The file a `use` path names.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Located {
    /// The file, normalised: the path the module is loaded and known by.
    pub file: PathBuf,
    /// How many leading segments of the path name the file (directories on
    /// the way included); the segments after them name an item in it. At
    /// least 1.
    pub file_segments: usize,
}

/// A `use` path that names no file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NotFound {
    /// The index of the segment the search stopped at.
    pub segment: usize,
    /// The directory that segment was looked for in, normalised.
    pub directory: PathBuf,
    pub reason: NotFoundReason,
}

/// Why a segment of a `use` path names no file.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NotFoundReason {
    /// The directory holds neither `segment.xur` nor a directory `segment`,
    /// and is not itself a module the segment could be an item of.
    NoFileOrDirectory,
    /// The path ends at the directory `segment`, which has no `lib.xur`.
    DirectoryWithoutLib,
    /// The tree is not a file import: its base is [`UseBase::Scope`].
    NotAFilePath,
}

impl NotFound {
    /// A sentence saying what is missing, where `name` is the segment's
    /// text.
    pub fn describe(&self, name: &str) -> String {
        let directory = display_directory(&self.directory);
        match self.reason {
            NotFoundReason::NoFileOrDirectory => format!(
                "there is no file `{name}.{EXTENSION}` and no directory `{name}` in {directory}"
            ),
            NotFoundReason::DirectoryWithoutLib => {
                format!("the directory `{name}` in {directory} has no `{DIRECTORY_MODULE}`")
            }
            NotFoundReason::NotAFilePath => {
                format!("`{name}` is a name in scope, not a script file")
            }
        }
    }
}

/// How a directory is named in a message: the working directory has an
/// empty path.
fn display_directory(directory: &Path) -> String {
    if directory.as_os_str().is_empty() {
        "the working directory".to_owned()
    } else {
        format!("`{}`", directory.display())
    }
}

/// The directory a file-naming `use` in the file `importer` starts at for
/// `base`, normalised. Paths are relative to the working directory, as
/// `importer` and `project_root` are.
pub fn base_directory(project_root: &Path, importer: &Path, base: FileBase) -> PathBuf {
    let importer_directory = importer.parent().unwrap_or(Path::new(""));
    match base {
        FileBase::ProjectRoot => normalize(project_root),
        FileBase::ImporterDirectory => normalize(importer_directory),
        FileBase::Parent { levels } => {
            let mut directory = importer_directory.to_path_buf();
            for _ in 0..levels {
                directory.push("..");
            }
            normalize(&directory)
        }
    }
}

/// Finds the file the `use` path `tree`, written in the file `importer`,
/// names: see the [module documentation](self) for the rule.
///
/// `project_root` is the directory `::` stands for
/// ([`Program::project_root`](crate::Program::project_root)). Fails with
/// the segment the search stopped at.
pub fn locate(
    file_loader: &dyn FileLoader,
    project_root: &Path,
    importer: &Path,
    tree: &UseTree,
) -> Result<Located, NotFound> {
    let UseBase::File { base, .. } = tree.base else {
        return Err(NotFound {
            segment: 0,
            directory: PathBuf::new(),
            reason: NotFoundReason::NotAFilePath,
        });
    };
    let mut directory = base_directory(project_root, importer, base);
    let segments = &tree.path.segments;
    for (index, segment) in segments.iter().enumerate() {
        let name = segment.ident.name.as_str();
        let file = directory.join(format!("{name}.{EXTENSION}"));
        if file_loader.is_file(&file) {
            return Ok(Located {
                file,
                file_segments: index + 1,
            });
        }
        let entered = directory.join(name);
        if file_loader.is_dir(&entered) {
            directory = entered;
            continue;
        }
        // Inside a directory the path named, a name that is no file may be
        // an item of the directory's own module.
        let directory_module = directory.join(DIRECTORY_MODULE);
        if index > 0 && file_loader.is_file(&directory_module) {
            return Ok(Located {
                file: directory_module,
                file_segments: index,
            });
        }
        return Err(NotFound {
            segment: index,
            directory,
            reason: NotFoundReason::NoFileOrDirectory,
        });
    }
    // Every segment was a directory.
    let directory_module = directory.join(DIRECTORY_MODULE);
    if file_loader.is_file(&directory_module) {
        return Ok(Located {
            file: directory_module,
            file_segments: segments.len(),
        });
    }
    directory.pop();
    Err(NotFound {
        segment: segments.len() - 1,
        directory,
        reason: NotFoundReason::DirectoryWithoutLib,
    })
}

/// The names that can be written next in a file-naming `use` in the file
/// `importer`, after `base` and the directory segments `directories`: one
/// entry per script file (named without its extension) and per directory,
/// sorted by name.
///
/// A file and a directory of the same name are listed once, as the file,
/// which is what the name loads. Names that cannot be written as a path
/// segment are left out. Empty if `directories` does not lead through
/// directories only, or the loader cannot list them: after a file, what
/// follows is an item of its module, not a file.
pub fn candidates(
    file_loader: &dyn FileLoader,
    project_root: &Path,
    importer: &Path,
    base: FileBase,
    directories: &[&str],
) -> Vec<DirEntry> {
    let mut directory = base_directory(project_root, importer, base);
    for name in directories {
        if file_loader.is_file(&directory.join(format!("{name}.{EXTENSION}"))) {
            return Vec::new();
        }
        directory.push(name);
        if !file_loader.is_dir(&directory) {
            return Vec::new();
        }
    }
    let Ok(entries) = file_loader.read_dir(&directory) else {
        return Vec::new();
    };
    let mut names: Vec<DirEntry> = Vec::new();
    for entry in entries {
        let name = if entry.is_dir {
            entry.name.as_str()
        } else {
            match Path::new(&entry.name).extension() {
                Some(extension) if extension == EXTENSION => entry
                    .name
                    .strip_suffix(&format!(".{EXTENSION}"))
                    .expect("the extension was just seen"),
                _ => continue,
            }
        };
        if !is_path_segment(name) {
            continue;
        }
        match names.iter_mut().find(|listed| listed.name == name) {
            // The file is what the name loads.
            Some(listed) => listed.is_dir &= entry.is_dir,
            None => names.push(DirEntry {
                name: name.to_owned(),
                is_dir: entry.is_dir,
            }),
        }
    }
    names.sort();
    names
}

/// A `use` path as it is written, base included: `super::util::helper`.
pub fn written_path(tree: &UseTree) -> String {
    let base = match tree.base {
        UseBase::Scope => String::new(),
        UseBase::File { base, .. } => match base {
            FileBase::ProjectRoot => "::".to_owned(),
            FileBase::ImporterDirectory => "self::".to_owned(),
            FileBase::Parent { levels } => "super::".repeat(levels as usize),
        },
    };
    let names: Vec<_> = tree
        .path
        .segments
        .iter()
        .map(|segment| segment.ident.name.as_str())
        .collect();
    format!("{base}{}", names.join("::"))
}

/// Whether `name` can be written as a segment of a file-naming `use` path:
/// an identifier that is not a keyword, `self` or `super`.
fn is_path_segment(name: &str) -> bool {
    if matches!(name, "self" | "super") {
        return false;
    }
    let (tokens, errors) = Lexer::new(name).tokenise();
    errors.is_empty()
        && matches!(
            tokens.as_slice(),
            [first, rest @ ..]
                if first.kind == TokenKind::Ident(name)
                    && rest.iter().all(|token| token.kind == TokenKind::Eof)
        )
}

#[cfg(test)]
mod tests {
    use xur_ast::{ItemKind, NodeIdGen};
    use xur_span::{MemoryFileLoader, SourceMap};

    use super::*;

    /// The first tree of the `use` declaration `src`.
    fn tree(src: &str) -> UseTree {
        let file = SourceMap::new().add_file("use.xur", src);
        let (module, diags) = xur_parser::parse_file(&file, &mut NodeIdGen::default());
        assert_eq!(diags, []);
        match &module.items[0].kind {
            ItemKind::Use(trees) => trees[0].clone(),
            other => panic!("not a use: {other:?}"),
        }
    }

    fn files(paths: &[&str]) -> MemoryFileLoader {
        MemoryFileLoader::new(paths.iter().map(|&path| (path, "")))
    }

    fn found(file: &str, file_segments: usize) -> Result<Located, NotFound> {
        Ok(Located {
            file: PathBuf::from(file),
            file_segments,
        })
    }

    fn missing(
        segment: usize,
        directory: &str,
        reason: NotFoundReason,
    ) -> Result<Located, NotFound> {
        Err(NotFound {
            segment,
            directory: PathBuf::from(directory),
            reason,
        })
    }

    #[test]
    fn each_base_starts_at_its_directory() {
        let root = Path::new("game");
        let importer = Path::new("game/ui/panels/main.xur");
        let base = |base| base_directory(root, importer, base);
        assert_eq!(base(FileBase::ProjectRoot), Path::new("game"));
        assert_eq!(
            base(FileBase::ImporterDirectory),
            Path::new("game/ui/panels")
        );
        assert_eq!(base(FileBase::Parent { levels: 1 }), Path::new("game/ui"));
        assert_eq!(base(FileBase::Parent { levels: 2 }), Path::new("game"));
        // Above the working directory the path keeps its `..`.
        assert_eq!(base(FileBase::Parent { levels: 4 }), Path::new(".."));
        // A file in the working directory has the empty path as directory.
        assert_eq!(
            base_directory(Path::new(""), Path::new("main.xur"), FileBase::ProjectRoot),
            Path::new("")
        );
        assert_eq!(
            base_directory(
                Path::new(""),
                Path::new("main.xur"),
                FileBase::Parent { levels: 1 }
            ),
            Path::new("..")
        );
    }

    #[test]
    fn a_file_is_found_from_each_base() {
        let loader = files(&[
            "game/main.xur",
            "game/proxies.xur",
            "game/ui/panels/main.xur",
            "game/ui/panels/rows.xur",
            "game/ui/theme.xur",
        ]);
        let locate = |src: &str| {
            locate(
                &loader,
                Path::new("game"),
                Path::new("game/ui/panels/main.xur"),
                &tree(src),
            )
        };
        assert_eq!(locate("use ::proxies;"), found("game/proxies.xur", 1));
        assert_eq!(
            locate("use self::rows;"),
            found("game/ui/panels/rows.xur", 1)
        );
        assert_eq!(locate("use super::theme;"), found("game/ui/theme.xur", 1));
        assert_eq!(
            locate("use super::super::proxies;"),
            found("game/proxies.xur", 1)
        );
        // What follows the file names an item, whatever it is.
        assert_eq!(
            locate("use ::proxies::Player::new;"),
            found("game/proxies.xur", 1)
        );
        assert_eq!(locate("use ::ui::theme;"), found("game/ui/theme.xur", 2));
        assert_eq!(
            locate("use ::ui::panels::rows::Row;"),
            found("game/ui/panels/rows.xur", 3)
        );
    }

    #[test]
    fn a_file_wins_over_a_directory_of_the_same_name() {
        let loader = files(&["main.xur", "net.xur", "net/http.xur"]);
        let locate = |src: &str| locate(&loader, Path::new(""), Path::new("main.xur"), &tree(src));
        assert_eq!(locate("use ::net;"), found("net.xur", 1));
        // `http` is then an item of `net.xur`, not the file in `net/`.
        assert_eq!(locate("use ::net::http;"), found("net.xur", 1));
    }

    #[test]
    fn a_directory_is_its_lib_file() {
        let loader = files(&[
            "main.xur",
            "sts2/map/lib.xur",
            "sts2/map/tiles.xur",
            "sts2/lib.xur",
            "empty/notes.txt",
        ]);
        let locate = |src: &str| locate(&loader, Path::new(""), Path::new("main.xur"), &tree(src));
        assert_eq!(locate("use ::sts2;"), found("sts2/lib.xur", 1));
        assert_eq!(locate("use ::sts2::map;"), found("sts2/map/lib.xur", 2));
        // A file in the directory comes before an item of its `lib.xur`.
        assert_eq!(
            locate("use ::sts2::map::tiles;"),
            found("sts2/map/tiles.xur", 3)
        );
        assert_eq!(
            locate("use ::sts2::map::Tile;"),
            found("sts2/map/lib.xur", 2)
        );
        assert_eq!(locate("use ::sts2::Act::One;"), found("sts2/lib.xur", 1));
        assert_eq!(
            locate("use ::empty;"),
            missing(0, "", NotFoundReason::DirectoryWithoutLib)
        );
        assert_eq!(
            locate("use ::empty::notes;"),
            missing(1, "empty", NotFoundReason::NoFileOrDirectory)
        );
    }

    #[test]
    fn the_segment_that_names_nothing_is_reported() {
        let loader = files(&["src/main.xur", "src/net/http.xur", "lib.xur"]);
        let locate = |src: &str| {
            locate(
                &loader,
                Path::new("src"),
                Path::new("src/main.xur"),
                &tree(src),
            )
        };
        assert_eq!(
            locate("use ::proxies;"),
            missing(0, "src", NotFoundReason::NoFileOrDirectory)
        );
        // The root's own `lib.xur` is not what a first segment falls back
        // to: no segment named that directory.
        assert_eq!(
            locate("use super::Thing;"),
            missing(0, "", NotFoundReason::NoFileOrDirectory)
        );
        assert_eq!(
            locate("use ::net::ftp::get;"),
            missing(1, "src/net", NotFoundReason::NoFileOrDirectory)
        );
        assert_eq!(
            locate("use ::net;"),
            missing(0, "src", NotFoundReason::DirectoryWithoutLib)
        );
        assert_eq!(
            locate("use std::io;"),
            missing(0, "", NotFoundReason::NotAFilePath)
        );

        let not_found = locate("use ::net::ftp::get;").unwrap_err();
        assert_eq!(
            not_found.describe("ftp"),
            "there is no file `ftp.xur` and no directory `ftp` in `src/net`"
        );
        let not_found = locate("use ::net;").unwrap_err();
        assert_eq!(
            not_found.describe("net"),
            "the directory `net` in `src` has no `lib.xur`"
        );
        let not_found = locate("use super::Thing;").unwrap_err();
        assert_eq!(
            not_found.describe("Thing"),
            "there is no file `Thing.xur` and no directory `Thing` in the working directory"
        );
    }

    fn entry(name: &str, is_dir: bool) -> DirEntry {
        DirEntry {
            name: name.to_owned(),
            is_dir,
        }
    }

    #[test]
    fn candidates_are_the_script_files_and_directories() {
        let loader = files(&[
            "game/main.xur",
            "game/proxies.xur",
            "game/notes.txt",
            "game/my-notes.xur",
            "game/match.xur",
            "game/net.xur",
            "game/net/http.xur",
            "game/ui/panels/rows.xur",
            "game/ui/theme.xur",
            "shared/util.xur",
        ]);
        let root = Path::new("game");
        let importer = Path::new("game/ui/panels/rows.xur");
        let list =
            |base, directories: &[&str]| candidates(&loader, root, importer, base, directories);

        // Script files without their extension; no other files, and no
        // names that are not identifiers. `net` is the file.
        assert_eq!(
            list(FileBase::ProjectRoot, &[]),
            [
                entry("main", false),
                entry("net", false),
                entry("proxies", false),
                entry("ui", true),
            ]
        );
        assert_eq!(
            list(FileBase::ProjectRoot, &["ui"]),
            [entry("panels", true), entry("theme", false)]
        );
        assert_eq!(
            list(FileBase::ImporterDirectory, &[]),
            [entry("rows", false)]
        );
        assert_eq!(
            list(FileBase::Parent { levels: 1 }, &[]),
            [entry("panels", true), entry("theme", false)]
        );
        assert_eq!(
            list(FileBase::Parent { levels: 3 }, &["shared"]),
            [entry("util", false)]
        );
        // After a file come its items, and a missing directory has nothing.
        assert_eq!(list(FileBase::ProjectRoot, &["net"]), []);
        assert_eq!(list(FileBase::ProjectRoot, &["proxies"]), []);
        assert_eq!(list(FileBase::ProjectRoot, &["nowhere"]), []);
    }

    #[test]
    fn candidates_in_the_working_directory() {
        let loader = files(&["main.xur", "helpers.xur", "lib/math.xur"]);
        assert_eq!(
            candidates(
                &loader,
                Path::new(""),
                Path::new("main.xur"),
                FileBase::ProjectRoot,
                &[]
            ),
            [
                entry("helpers", false),
                entry("lib", true),
                entry("main", false)
            ]
        );
    }
}
