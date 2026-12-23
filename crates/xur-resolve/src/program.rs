use std::collections::{HashMap, HashSet};
use std::fmt;
use std::io;
use std::path::{Path, PathBuf};

use xur_errors::Diag;
use xur_span::FileLoader;

use crate::NativeProvider;

use crate::loader::{Loader, normalize};
use crate::{Crate, LangItems, ModuleIdx, ParseCache, Resolutions, resolve_modules};

/// A loaded, name-resolved program that can grow while it runs.
///
/// [`Program::load`] loads the root file and every module it imports with
/// a literal path or names in a `use`. [`Program::import`] adds more modules
/// later, as a dynamic `std::import` does; existing definitions, node ids
/// and spans stay valid.
///
/// Every file of a program shares one project root, the directory a
/// `use ::name;` starts at: by default the directory of the root file, or
/// the one given in [`LoadOptions::project_root`].
pub struct Program {
    pub krate: Crate,
    natives: Box<dyn NativeProvider>,
    /// Only `None` while a batch of modules is being resolved.
    resolutions: Option<Resolutions>,
    loader: Loader,
    /// The errors found in each module when it was loaded, for the modules
    /// that had any. A module stays loaded whatever is wrong with it, so
    /// these are what a later import of it reports.
    module_errors: HashMap<ModuleIdx, Vec<Diag>>,
}

/// Names the files that are loaded, not what is in them.
impl fmt::Debug for Program {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let paths: Vec<_> = self.krate.modules.iter().map(|file| &file.path).collect();
        f.debug_struct("Program")
            .field("root", &self.krate.root)
            .field("modules", &paths)
            .finish_non_exhaustive()
    }
}

/// How [`Program::load_with_options`] loads a program. The default is what
/// [`Program::load`] does without a prelude.
#[derive(Debug, Clone, Copy, Default)]
pub struct LoadOptions<'a> {
    /// Source loaded as module 0, whose public items are in scope
    /// everywhere: the standard library's `PRELUDE` constant, or a
    /// replacement for it.
    pub prelude: Option<&'a str>,
    /// Shares the parsed prelude with the other programs loaded with this
    /// cache and the same prelude text.
    pub parse_cache: Option<&'a ParseCache>,
    /// The directory `use ::name;` starts at, relative to the working
    /// directory like every path of the program. `None` is the directory
    /// of the root file. A host that loads a file which is not the entry
    /// script of its project (an editor analysing one file of many, a
    /// plugin directory run file by file) names the project's directory
    /// here.
    pub project_root: Option<&'a Path>,
}

/// What [`Program::import`] found or loaded.
#[derive(Debug)]
pub struct Import {
    pub module: ModuleIdx,
    /// Whether this call loaded the module, rather than finding it loaded.
    /// Loading adds definitions, so indexes over the program need updating.
    pub newly_loaded: bool,
    /// The errors of the module and of every module it imports with a
    /// literal path. They are reported by every import of the module, not
    /// only the one that loaded it: a module with errors must not be used.
    pub diags: Vec<Diag>,
}

impl Program {
    /// Loads and resolves the program rooted at `root`, with the native
    /// modules of `natives` (such as `std`) available by name.
    ///
    /// When `prelude` is `Some`, its source is loaded as module 0 and its
    /// public items are in scope everywhere. Pass the standard library's
    /// `PRELUDE` constant, or your own source to replace it.
    ///
    /// Fails only if `root` itself cannot be read; everything else wrong
    /// with the program is returned as diagnostics.
    pub fn load(
        root: &Path,
        file_loader: Box<dyn FileLoader>,
        natives: Box<dyn NativeProvider>,
        prelude: Option<&str>,
    ) -> io::Result<(Self, Vec<Diag>)> {
        let options = LoadOptions {
            prelude,
            ..LoadOptions::default()
        };
        Self::load_with_options(root, file_loader, natives, options)
    }

    /// Like [`Program::load`], sharing the parsed prelude with the other
    /// programs loaded with `cache` and the same prelude text. For tools
    /// that load a program again and again, as on every edit of a file.
    pub fn load_with_cache(
        root: &Path,
        file_loader: Box<dyn FileLoader>,
        natives: Box<dyn NativeProvider>,
        prelude: Option<&str>,
        cache: &ParseCache,
    ) -> io::Result<(Self, Vec<Diag>)> {
        let options = LoadOptions {
            prelude,
            parse_cache: Some(cache),
            ..LoadOptions::default()
        };
        Self::load_with_options(root, file_loader, natives, options)
    }

    /// Like [`Program::load`], with everything that can be chosen about
    /// loading in `options`: the prelude, a parse cache and the project
    /// root.
    pub fn load_with_options(
        root: &Path,
        file_loader: Box<dyn FileLoader>,
        natives: Box<dyn NativeProvider>,
        options: LoadOptions<'_>,
    ) -> io::Result<(Self, Vec<Diag>)> {
        let LoadOptions {
            prelude,
            parse_cache: cache,
            project_root,
        } = options;
        let project_root = match project_root {
            Some(project_root) => normalize(project_root),
            None => normalize(root.parent().unwrap_or(Path::new(""))),
        };
        let src = file_loader.read_file(root)?;
        let mut loader = Loader::new(file_loader, project_root);
        let mut diags = Vec::new();
        let mut krate = match prelude {
            Some(prelude_src) => Crate::with_prelude(&mut loader, &mut diags, prelude_src, cache),
            None => Crate::without_prelude(),
        };
        let root = loader.add_tree(&mut krate, normalize(root), src, &mut diags);
        debug_assert_eq!(root, krate.root);

        let loaded = 0..krate.modules.len();
        crate::expand::expand_macros(
            &mut krate,
            loaded,
            natives.as_ref(),
            &mut loader.ids,
            &mut diags,
        );

        let resolutions = Resolutions::new(&natives.modules());
        let (resolutions, resolve_diags) = resolve_modules(
            &krate,
            natives.as_ref(),
            resolutions,
            0..krate.modules.len(),
        );
        diags.extend(resolve_diags);
        let mut program = Self {
            krate,
            natives,
            resolutions: Some(resolutions),
            loader,
            module_errors: HashMap::new(),
        };
        program.remember_errors(&diags, root);
        Ok((program, diags))
    }

    /// The prelude definitions the language itself relies on: `None` if the
    /// program was loaded without a prelude, or with one that does not
    /// define them.
    pub fn lang_items(&self) -> Option<LangItems> {
        LangItems::new(self)
    }

    pub fn resolutions(&self) -> &Resolutions {
        self.resolutions
            .as_ref()
            .expect("resolutions are only taken while resolving")
    }

    /// The directory a `use ::name;` in any file of this program starts
    /// at, normalised and relative to the working directory (empty for the
    /// working directory itself): the directory of the root file, unless
    /// the program was loaded with another
    /// ([`LoadOptions::project_root`]). Modules imported later share it.
    pub fn project_root(&self) -> &Path {
        self.loader.project_root()
    }

    /// The loader this program reads files and probes directories with.
    pub fn file_loader(&self) -> &dyn FileLoader {
        self.loader.file_loader()
    }

    /// The module loaded from exactly the file `path` (relative to the
    /// working directory; normalised here), if it is loaded. Unlike
    /// [`Program::loaded`] a directory is not taken for its `lib.xur`.
    pub fn module_at(&self, path: &Path) -> Option<ModuleIdx> {
        self.loader.loaded(&normalize(path))
    }

    /// The files of the loaded modules that load the file `file` (as
    /// [`Program::module_at`] takes it) with a `use` or a literal-path
    /// `std::import`, in the order they were loaded. A file that imports
    /// itself is included. Empty if `file` is not loaded.
    pub fn importers_of(&self, file: &Path) -> Vec<&Path> {
        let Some(target) = self.module_at(file) else {
            return Vec::new();
        };
        self.krate
            .modules
            .iter()
            .filter(|module| module.dependencies().any(|loaded| loaded == target))
            .map(|module| module.path.as_path())
            .collect()
    }

    /// The file `path` (relative to the working directory) names as a
    /// module: the path normalised, or the `lib.xur` inside it if it is a
    /// directory. Directories are as the program's file loader sees them.
    pub fn module_file(&self, path: &Path) -> PathBuf {
        self.loader.module_file(normalize(path))
    }

    /// The module loaded from `path` (relative to the working directory, a
    /// file or a directory with a `lib.xur`), if it has been loaded. It may
    /// have errors; [`Program::import`] reports those.
    pub fn loaded(&self, path: &Path) -> Option<ModuleIdx> {
        self.loader.loaded(&self.module_file(path))
    }

    /// Loads and resolves the module at `path` (relative to the working
    /// directory) and anything it imports, unless already loaded.
    ///
    /// Fails if `path` cannot be read; nothing is remembered then, so a
    /// later import reads the file again.
    pub fn import(&mut self, path: &Path) -> io::Result<Import> {
        let path = self.module_file(path);
        if let Some(module) = self.loader.loaded(&path) {
            return Ok(Import {
                module,
                newly_loaded: false,
                diags: self.errors_of(module),
            });
        }
        let src = self.loader.read(&path)?;
        let first_new = self.krate.modules.len();
        let mut diags = Vec::new();
        let module = self.loader.add_tree(&mut self.krate, path, src, &mut diags);
        diags.extend(self.resolve_new_modules(first_new));
        self.remember_errors(&diags, module);
        Ok(Import {
            module,
            newly_loaded: true,
            diags,
        })
    }

    /// Expands the macros of the modules from index `first_new` on and
    /// resolves them, returning what is wrong with them.
    fn resolve_new_modules(&mut self, first_new: usize) -> Vec<Diag> {
        let mut diags = Vec::new();
        let new = first_new..self.krate.modules.len();
        crate::expand::expand_macros(
            &mut self.krate,
            new.clone(),
            self.natives.as_ref(),
            &mut self.loader.ids,
            &mut diags,
        );
        let resolutions = self
            .resolutions
            .take()
            .expect("resolutions are only taken while resolving");
        let (resolutions, resolve_diags) =
            resolve_modules(&self.krate, self.natives.as_ref(), resolutions, new);
        self.resolutions = Some(resolutions);
        diags.extend(resolve_diags);
        diags
    }

    /// Files each of `diags` under the module whose source it points into,
    /// or under `fallback` if it points into no module (generated code).
    fn remember_errors(&mut self, diags: &[Diag], fallback: ModuleIdx) {
        for diag in diags {
            let module = self
                .krate
                .modules
                .iter()
                .position(|module| {
                    let file = module.ast.span;
                    (file.start..=file.end).contains(&diag.span.start)
                })
                .map_or(fallback, ModuleIdx);
            self.module_errors
                .entry(module)
                .or_default()
                .push(diag.clone());
        }
    }

    /// The remembered errors of `module` and of every module it reaches
    /// through literal-path imports and `use`s of script files.
    fn errors_of(&self, module: ModuleIdx) -> Vec<Diag> {
        if self.module_errors.is_empty() {
            return Vec::new();
        }
        let mut diags = Vec::new();
        let mut seen = HashSet::from([module]);
        let mut pending = vec![module];
        while let Some(module) = pending.pop() {
            diags.extend(
                self.module_errors
                    .get(&module)
                    .into_iter()
                    .flatten()
                    .cloned(),
            );
            let mut imports: Vec<_> = self.krate.module(module).dependencies().collect();
            imports.sort_by_key(|import| import.0);
            pending.extend(imports.into_iter().filter(|&import| seen.insert(import)));
        }
        diags
    }

    /// Appends an in-memory module named `name` with source `src` and resolves
    /// just it — like [`Self::import`] but without reading a file. Each REPL
    /// entry is a new module; existing definitions, node ids and spans stay
    /// valid. Diagnostics are for the new module only.
    pub fn import_source(&mut self, name: &str, src: &str) -> (ModuleIdx, Vec<Diag>) {
        let first_new = self.krate.modules.len();
        let mut diags = Vec::new();
        let idx = self.loader.add_tree(
            &mut self.krate,
            PathBuf::from(name),
            src.to_owned(),
            &mut diags,
        );
        diags.extend(self.resolve_new_modules(first_new));
        (idx, diags)
    }

    /// Promotes module `module`'s top-level definitions into the prelude, so
    /// they are in scope unqualified in later-imported modules. The REPL calls
    /// this after a successful entry so subsequent lines see its bindings.
    /// Does nothing in a program loaded without a prelude.
    pub fn promote_to_prelude(&mut self, module: ModuleIdx) {
        let Some(prelude) = self.krate.prelude else {
            return;
        };
        let (from, prelude) = {
            let res = self.resolutions();
            (res.module_defs[module.0], res.module_defs[prelude.0])
        };
        self.resolutions
            .as_mut()
            .expect("resolutions are only taken while resolving")
            .promote_to_prelude(from, prelude);
    }
}
