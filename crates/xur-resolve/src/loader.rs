//! Loading every module reachable from the root file.
//!
//! `std::import(path)` is an ordinary function returning a module value, so
//! it can be called anywhere with any string. Calls whose path is a string
//! literal are found here and their files loaded ahead of time: missing
//! files are reported before the program runs, and the module's names can
//! be resolved statically. Other calls load their module at runtime.
//!
//! A `use` that names a script file (`use ::proxies;`, `use self::ui;`,
//! `use super::util;`) is loaded here too: [`use_path`](crate::use_path)
//! says which file it names, and the `use` then binds the same module a
//! `std::import` of that file would.
//!
//! `std::import` paths are relative to the importing file; a `use` path
//! starts at the project root, the importing file's directory or a parent
//! of it. Each file is loaded once however often and however it is
//! imported, so import cycles are fine. Nothing runs when a file is
//! loaded.

use std::collections::{HashMap, HashSet};
use std::io;
use std::path::{Component, Path, PathBuf};
use std::sync::Arc;

use xur_ast::visit::{self, Visitor};
use xur_ast::{
    Expr, ExprKind, ItemKind, Lit, LitKind, Module, NodeId, NodeIdGen, UseBase, UseTree,
};
use xur_errors::Diag;
use xur_parser::parse_file;
use xur_span::{FileLoader, SourceMap, Span, Symbol};

use crate::parse_cache::{ParseCache, ParsedPrelude};
use crate::use_path;

/// Index of a module in [`Crate::modules`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct ModuleIdx(pub usize);

/// Every module of a program, parsed.
#[derive(Debug)]
pub struct Crate {
    pub source_map: SourceMap,
    pub modules: Vec<LoadedModule>,
    /// The file the program was started from.
    pub root: ModuleIdx,
    /// The built-in prelude, whose public items are in scope everywhere,
    /// if the program was loaded with one.
    pub prelude: Option<ModuleIdx>,
}

impl Crate {
    /// A crate containing only the prelude, ready for its root module to be
    /// added next. The prelude source is provided by the caller (typically
    /// from the standard library's generated `PRELUDE` constant).
    ///
    /// With a `cache`, the prelude's tree is taken from it if it was parsed
    /// from this same text, and left in it otherwise.
    pub(crate) fn with_prelude(
        loader: &mut Loader,
        diags: &mut Vec<Diag>,
        prelude: &str,
        cache: Option<&ParseCache>,
    ) -> Self {
        let mut krate = Self {
            source_map: SourceMap::new(),
            modules: Vec::new(),
            prelude: Some(ModuleIdx(0)),
            root: ModuleIdx(1),
        };
        let path = PathBuf::from("<prelude>");
        let idx = match cache.and_then(|cache| cache.prelude(prelude)) {
            Some(parsed) => {
                diags.extend(parsed.diags.iter().cloned());
                loader.ids = parsed.node_ids.clone();
                let file = krate
                    .source_map
                    .add_file(path.display().to_string(), prelude);
                debug_assert_eq!(file.span(), parsed.ast.span);
                loader.add_parsed(&mut krate, path, Arc::clone(&parsed.ast))
            }
            None => {
                let first_diag = diags.len();
                let idx = loader.add_tree(&mut krate, path, prelude.to_owned(), diags);
                // A prelude that imports files is more than one tree, and
                // the others are not kept.
                if let (Some(cache), 1) = (cache, krate.modules.len()) {
                    cache.set_prelude(ParsedPrelude {
                        source: prelude.to_owned(),
                        ast: Arc::clone(&krate.modules[idx.0].ast),
                        node_ids: loader.ids.clone(),
                        diags: diags[first_diag..].to_vec(),
                    });
                }
                idx
            }
        };
        debug_assert_eq!(Some(idx), krate.prelude);
        krate.modules[idx.0].name = Symbol::intern("prelude");
        krate
    }

    /// A crate with no prelude — the root module will be module 0.
    pub(crate) fn without_prelude() -> Self {
        Self {
            source_map: SourceMap::new(),
            modules: Vec::new(),
            prelude: None,
            root: ModuleIdx(0),
        }
    }

    pub fn module(&self, idx: ModuleIdx) -> &LoadedModule {
        &self.modules[idx.0]
    }
}

/// One file of a program, parsed.
#[derive(Debug)]
pub struct LoadedModule {
    /// The file stem, e.g. `math` for `math.xur`.
    pub name: Symbol,
    pub path: PathBuf,
    /// The module's syntax tree, shared with whatever indexes it. Macro
    /// expansion replaces it with a tree that includes the generated items.
    pub ast: Arc<Module>,
    /// The module loaded by each `std::import` call with a literal path,
    /// keyed by the node id of the call's `std::import` path.
    pub imports: HashMap<NodeId, ModuleIdx>,
    /// The file each `use` that names a script file loads, keyed by the
    /// node id of the [`UseTree`]'s path. A `use` whose file was not found
    /// has no entry.
    pub uses: HashMap<NodeId, UseFile>,
    /// The file-naming `use` paths that were reported as naming no file.
    pub(crate) unlocated_uses: HashSet<NodeId>,
}

impl LoadedModule {
    /// Every module this one loads by a literal-path `std::import` or a
    /// `use` of a script file, in no particular order and possibly
    /// repeated.
    pub fn dependencies(&self) -> impl Iterator<Item = ModuleIdx> + '_ {
        let used = self.uses.values().map(|used| used.module);
        self.imports.values().copied().chain(used)
    }
}

/// The script file a `use` path names.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct UseFile {
    /// The module loaded from the file.
    pub module: ModuleIdx,
    /// How many leading segments of the path name the file, directories on
    /// the way included. The segments after them name an item in the
    /// module; the segment at `file_segments - 1` is the module itself.
    pub file_segments: usize,
}

/// A `std::import("path")` call with a literal path.
struct Import {
    /// The node id of the call's `std::import` path.
    callee: NodeId,
    path: PathBuf,
    /// The span of the path literal.
    span: Span,
}

/// If `expr` is `std::import("path")` with a literal path, returns the node
/// id of its `std::import` path, the path and the literal's span.
///
/// Imports are recognised by their syntax, since files must be loaded
/// before names can be resolved.
pub(crate) fn static_import(expr: &Expr) -> Option<(NodeId, &str, Span)> {
    let ExprKind::Call(callee, args) = &expr.kind else {
        return None;
    };
    let ExprKind::Path(path) = &callee.kind else {
        return None;
    };
    let is_std_import = matches!(
        path.segments.as_slice(),
        [std, import]
            if std.ident.name.as_str() == "std"
                && import.ident.name.as_str() == "import"
                && std.args.is_none()
                && import.args.is_none()
    );
    match args.as_slice() {
        [
            Expr {
                kind:
                    ExprKind::Lit(Lit {
                        kind: LitKind::Str(relative),
                        span,
                    }),
                ..
            },
        ] if is_std_import => Some((path.id, relative, *span)),
        _ => None,
    }
}

/// Collects the literal-path imports in a module, with paths as written.
struct ImportFinder(Vec<Import>);

impl<'ast> Visitor<'ast> for ImportFinder {
    fn visit_expr(&mut self, expr: &'ast Expr) {
        if let Some((callee, path, span)) = static_import(expr) {
            self.0.push(Import {
                callee,
                path: PathBuf::from(path),
                span,
            });
        }
        visit::walk_expr(self, expr);
    }
}

/// Loads files into a [`Crate`], remembering which are already loaded.
pub(crate) struct Loader {
    file_loader: Box<dyn FileLoader>,
    /// The directory `use ::name` paths start at, normalised.
    project_root: PathBuf,
    by_path: HashMap<PathBuf, ModuleIdx>,
    pub(crate) ids: NodeIdGen,
}

impl Loader {
    pub(crate) fn new(file_loader: Box<dyn FileLoader>, project_root: PathBuf) -> Self {
        Self {
            file_loader,
            project_root,
            by_path: HashMap::new(),
            ids: NodeIdGen::default(),
        }
    }

    pub(crate) fn file_loader(&self) -> &dyn FileLoader {
        self.file_loader.as_ref()
    }

    pub(crate) fn project_root(&self) -> &Path {
        &self.project_root
    }

    pub(crate) fn read(&self, path: &Path) -> io::Result<String> {
        self.file_loader.read_file(path)
    }

    /// The file a module path names: `path` itself, or the `lib.xur` inside
    /// it if the loader says it is a directory. `path` must be normalised.
    pub(crate) fn module_file(&self, path: PathBuf) -> PathBuf {
        if self.file_loader.is_dir(&path) {
            path.join("lib.xur")
        } else {
            path
        }
    }

    /// The module already loaded from `path`, which must be normalised.
    pub(crate) fn loaded(&self, path: &Path) -> Option<ModuleIdx> {
        self.by_path.get(path).copied()
    }

    /// Adds the module at `path` with source `src` and, transitively, every
    /// not yet loaded module it imports with a literal path or names in a
    /// `use`.
    pub(crate) fn add_tree(
        &mut self,
        krate: &mut Crate,
        path: PathBuf,
        src: String,
        diags: &mut Vec<Diag>,
    ) -> ModuleIdx {
        let first = self.add_module(krate, path, src, diags);
        let mut pending = vec![first];
        while let Some(idx) = pending.pop() {
            for mut import in find_imports(krate.module(idx)) {
                import.path = self.module_file(import.path);
                let loaded = self.load_file(krate, import.path, &mut pending, diags);
                match loaded {
                    Ok(target) => {
                        krate.modules[idx.0].imports.insert(import.callee, target);
                    }
                    Err((path, error)) => {
                        let message = format!("couldn't read `{}`: {error}", path.display());
                        diags.push(
                            Diag::error(message, import.span)
                                .with_label(import.span, "imported here"),
                        );
                    }
                }
            }
            self.load_used_files(krate, idx, &mut pending, diags);
        }
        first
    }

    /// The module of the file `path` (normalised), loading it if it is not
    /// loaded yet, in which case it joins `pending`. On failure gives the
    /// path back with the error.
    fn load_file(
        &mut self,
        krate: &mut Crate,
        path: PathBuf,
        pending: &mut Vec<ModuleIdx>,
        diags: &mut Vec<Diag>,
    ) -> Result<ModuleIdx, (PathBuf, io::Error)> {
        if let Some(loaded) = self.loaded(&path) {
            return Ok(loaded);
        }
        match self.read(&path) {
            Ok(src) => {
                let loaded = self.add_module(krate, path, src, diags);
                pending.push(loaded);
                Ok(loaded)
            }
            Err(error) => Err((path, error)),
        }
    }

    /// Loads the file every file-naming `use` of module `idx` names, and
    /// records it in the module's [`LoadedModule::uses`]. A path that names
    /// no file is reported on the segment the search stopped at.
    fn load_used_files(
        &mut self,
        krate: &mut Crate,
        idx: ModuleIdx,
        pending: &mut Vec<ModuleIdx>,
        diags: &mut Vec<Diag>,
    ) {
        let ast = Arc::clone(&krate.module(idx).ast);
        let importer = krate.module(idx).path.clone();
        for tree in file_uses(&ast) {
            let located = use_path::locate(
                self.file_loader.as_ref(),
                &self.project_root,
                &importer,
                tree,
            );
            let id = tree.path.id;
            let segments = &tree.path.segments;
            let (file_segments, loaded) = match located {
                Ok(located) => (
                    located.file_segments,
                    self.load_file(krate, located.file, pending, diags),
                ),
                Err(not_found) => {
                    let segment = segments[not_found.segment].ident;
                    diags.push(
                        Diag::error(
                            format!("unresolved import `{}`", use_path::written_path(tree)),
                            segment.span,
                        )
                        .with_label(segment.span, "no such script file")
                        .with_note(not_found.describe(segment.name.as_str())),
                    );
                    krate.modules[idx.0].unlocated_uses.insert(id);
                    continue;
                }
            };
            match loaded {
                Ok(module) => {
                    let used = UseFile {
                        module,
                        file_segments,
                    };
                    krate.modules[idx.0].uses.insert(id, used);
                }
                Err((path, error)) => {
                    let segment = segments[file_segments - 1].ident;
                    let message = format!("couldn't read `{}`: {error}", path.display());
                    diags.push(
                        Diag::error(message, segment.span).with_label(segment.span, "used here"),
                    );
                    krate.modules[idx.0].unlocated_uses.insert(id);
                }
            }
        }
    }

    /// Parses `src` as the module at `path`.
    fn add_module(
        &mut self,
        krate: &mut Crate,
        path: PathBuf,
        src: String,
        diags: &mut Vec<Diag>,
    ) -> ModuleIdx {
        let file = krate.source_map.add_file(path.display().to_string(), src);
        let (ast, parse_diags) = parse_file(&file, &mut self.ids);
        diags.extend(parse_diags);
        self.add_parsed(krate, path, Arc::new(ast))
    }

    /// Adds the module at `path`, whose file is the last one added to the
    /// source map and was parsed as `ast`.
    fn add_parsed(&mut self, krate: &mut Crate, path: PathBuf, ast: Arc<Module>) -> ModuleIdx {
        let idx = ModuleIdx(krate.modules.len());
        krate.modules.push(LoadedModule {
            name: module_name(&path),
            path: path.clone(),
            ast,
            imports: HashMap::new(),
            uses: HashMap::new(),
            unlocated_uses: HashSet::new(),
        });
        self.by_path.insert(path, idx);
        idx
    }
}

/// The literal-path `std::import` calls anywhere in `module`, with paths
/// relative to the working directory.
fn find_imports(module: &LoadedModule) -> Vec<Import> {
    let dir = module.path.parent().unwrap_or(Path::new(""));
    let mut finder = ImportFinder(Vec::new());
    finder.visit_module(&module.ast);
    finder
        .0
        .into_iter()
        .map(|import| Import {
            path: normalize(&dir.join(&import.path)),
            ..import
        })
        .collect()
}

/// The top-level `use` paths of `module` that name a script file.
fn file_uses(module: &Module) -> impl Iterator<Item = &UseTree> {
    module
        .items
        .iter()
        .filter_map(|item| match &item.kind {
            ItemKind::Use(trees) => Some(trees),
            _ => None,
        })
        .flatten()
        .filter(|tree| matches!(tree.base, UseBase::File { .. }))
}

/// A module is named after its file: `math` for `lib/math.xur`.
/// A `lib.xur` is named after its parent folder: `my_plugin` for
/// `my_plugin/lib.xur`.
pub(crate) fn module_name(path: &Path) -> Symbol {
    let stem = path.file_stem().unwrap_or(path.as_os_str());
    if stem == "lib"
        && let Some(parent) = path.parent().and_then(|p| p.file_name())
    {
        return Symbol::intern(&parent.to_string_lossy());
    }
    Symbol::intern(&stem.to_string_lossy())
}

/// Removes `.` and `..` components without touching the file system, so
/// the same file imported by different relative paths is loaded once.
pub(crate) fn normalize(path: &Path) -> PathBuf {
    let mut normalized = PathBuf::new();
    for component in path.components() {
        match component {
            Component::CurDir => {}
            Component::ParentDir
                if matches!(
                    normalized.components().next_back(),
                    Some(Component::Normal(_))
                ) =>
            {
                normalized.pop();
            }
            other => normalized.push(other),
        }
    }
    normalized
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Program;
    use xur_span::MemoryFileLoader;

    fn load(files: &[(&str, &str)]) -> (Crate, Vec<String>) {
        let loader = Box::new(MemoryFileLoader::new(files.iter().copied()));
        let (program, diags) = Program::load(
            Path::new(files[0].0),
            loader,
            Box::new(crate::tests::natives()),
            Some(crate::tests::TEST_PRELUDE),
        )
        .unwrap();
        (
            program.krate,
            diags.into_iter().map(|d| d.message).collect(),
        )
    }

    fn names(krate: &Crate) -> Vec<&str> {
        krate.modules.iter().map(|m| m.name.as_str()).collect()
    }

    #[test]
    fn loads_imports_transitively() {
        let (krate, diags) = load(&[
            (
                "src/main.xur",
                r#"const math = std::import("./lib/math.xur");"#,
            ),
            (
                "src/lib/math.xur",
                r#"const util = std::import("../util.xur");"#,
            ),
            ("src/util.xur", "fn helper() {}"),
        ]);
        assert_eq!(diags, Vec::<String>::new());
        assert_eq!(names(&krate), ["prelude", "main", "math", "util"]);
        assert_eq!(krate.module(krate.root).path, Path::new("src/main.xur"));
        assert_eq!(krate.modules[2].path, Path::new("src/lib/math.xur"));
        assert_eq!(krate.modules[3].path, Path::new("src/util.xur"));
    }

    #[test]
    fn each_file_is_loaded_once() {
        let (krate, diags) = load(&[
            (
                "a.xur",
                r#"const b = std::import("b.xur"); const b2 = std::import("./b.xur");"#,
            ),
            ("b.xur", r#"const a = std::import("a.xur");"#),
        ]);
        assert_eq!(diags, Vec::<String>::new());
        assert_eq!(names(&krate), ["prelude", "a", "b"]);
        let a = krate.module(krate.root);
        assert!(a.imports.values().all(|&target| target == ModuleIdx(2)));
        assert_eq!(krate.modules[2].imports.values().next(), Some(&krate.root));
    }

    #[test]
    fn missing_import_is_reported() {
        let (krate, diags) = load(&[("main.xur", r#"const m = std::import("missing.xur");"#)]);
        assert_eq!(diags, ["couldn't read `missing.xur`: file not found"]);
        assert!(krate.module(krate.root).imports.is_empty());
    }

    #[test]
    fn literal_imports_anywhere_are_loaded() {
        let (krate, diags) = load(&[
            (
                "main.xur",
                r#"fn f() { let mods = [std::import("m.xur")]; }"#,
            ),
            ("m.xur", ""),
        ]);
        assert_eq!(diags, Vec::<String>::new());
        assert_eq!(names(&krate), ["prelude", "main", "m"]);
    }

    #[test]
    fn dynamic_imports_are_left_for_runtime() {
        let (krate, diags) = load(&[("main.xur", "fn f(path: str) { std::import(path); }")]);
        assert_eq!(diags, Vec::<String>::new());
        assert!(krate.module(krate.root).imports.is_empty());
    }

    #[test]
    fn syntax_errors_in_imported_files_are_reported() {
        let (_, diags) = load(&[
            ("main.xur", r#"const m = std::import("m.xur");"#),
            ("m.xur", "fn f( {}"),
        ]);
        assert_eq!(diags.len(), 1);
    }

    #[test]
    fn normalize_paths() {
        assert_eq!(normalize(Path::new("a/./b/../c.xur")), Path::new("a/c.xur"));
        assert_eq!(normalize(Path::new("../x.xur")), Path::new("../x.xur"));
    }
}
