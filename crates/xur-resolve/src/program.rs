use std::io;
use std::path::{Path, PathBuf};

use xur_errors::Diag;
use xur_span::FileLoader;

use crate::NativeProvider;

use crate::loader::{Loader, normalize};
use crate::{Crate, LangItems, ModuleIdx, Resolutions, resolve_modules};

/// A loaded, name-resolved program that can grow while it runs.
///
/// [`Program::load`] loads the root file and every module it imports with
/// a literal path. [`Program::import`] adds more modules later, as a
/// dynamic `std::import` does; existing definitions, node ids and spans stay
/// valid.
pub struct Program {
    pub krate: Crate,
    natives: Box<dyn NativeProvider>,
    /// Only `None` while a batch of modules is being resolved.
    resolutions: Option<Resolutions>,
    loader: Loader,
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
        let src = file_loader.read_file(root)?;
        let mut loader = Loader::new(file_loader);
        let mut diags = Vec::new();
        let mut krate = match prelude {
            Some(prelude_src) => Crate::with_prelude(&mut loader, &mut diags, prelude_src),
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
        let program = Self {
            krate,
            natives,
            resolutions: Some(resolutions),
            loader,
        };
        Ok((program, diags))
    }

    /// The prelude definitions the language itself relies on.
    pub fn lang_items(&self) -> LangItems {
        LangItems::new(self)
    }

    pub fn resolutions(&self) -> &Resolutions {
        self.resolutions
            .as_ref()
            .expect("resolutions are only taken while resolving")
    }

    /// Loads and resolves the module at `path` (relative to the working
    /// directory) and anything it imports, unless already loaded.
    ///
    /// Fails if `path` cannot be read. Diagnostics are for the newly loaded
    /// modules only.
    pub fn import(&mut self, path: &Path) -> io::Result<(ModuleIdx, Vec<Diag>)> {
        let mut path = normalize(path);
        if path.is_dir() {
            path = path.join("lib.xur");
        }
        if let Some(loaded) = self.loader.loaded(&path) {
            return Ok((loaded, Vec::new()));
        }
        let src = self.loader.read(&path)?;
        let first_new = self.krate.modules.len();
        let mut diags = Vec::new();
        let idx = self.loader.add_tree(&mut self.krate, path, src, &mut diags);

        let new = first_new..self.krate.modules.len();
        crate::expand::expand_macros(
            &mut self.krate,
            new,
            self.natives.as_ref(),
            &mut self.loader.ids,
            &mut diags,
        );

        let resolutions = self
            .resolutions
            .take()
            .expect("resolutions are only taken while resolving");
        let (resolutions, resolve_diags) = resolve_modules(
            &self.krate,
            self.natives.as_ref(),
            resolutions,
            first_new..self.krate.modules.len(),
        );
        self.resolutions = Some(resolutions);
        diags.extend(resolve_diags);
        Ok((idx, diags))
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

        let new = first_new..self.krate.modules.len();
        crate::expand::expand_macros(
            &mut self.krate,
            new,
            self.natives.as_ref(),
            &mut self.loader.ids,
            &mut diags,
        );

        let resolutions = self
            .resolutions
            .take()
            .expect("resolutions are only taken while resolving");
        let (resolutions, resolve_diags) = resolve_modules(
            &self.krate,
            self.natives.as_ref(),
            resolutions,
            first_new..self.krate.modules.len(),
        );
        self.resolutions = Some(resolutions);
        diags.extend(resolve_diags);
        (idx, diags)
    }

    /// Promotes module `module`'s top-level definitions into the prelude, so
    /// they are in scope unqualified in later-imported modules. The REPL calls
    /// this after a successful entry so subsequent lines see its bindings.
    pub fn promote_to_prelude(&mut self, module: ModuleIdx) {
        let (from, prelude) = {
            let res = self.resolutions();
            (
                res.module_defs[module.0],
                res.module_defs[self.krate.prelude.0],
            )
        };
        self.resolutions
            .as_mut()
            .expect("resolutions are only taken while resolving")
            .promote_to_prelude(from, prelude);
    }
}
