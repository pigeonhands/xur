//! Importing a module while the program runs.

use std::path::Path;

use xur_resolve::DefId;
use xur_runtime::{RunResult, RuntimeError, RuntimeErrorKind, lock};

use crate::Shared;

impl Shared {
    /// Imports the module in the file `path` (as the program's loader names
    /// files) and returns its definition.
    ///
    /// A module imported before is found under the read lock, so importing
    /// it again neither waits for the program's other readers nor discards
    /// what they have cached. A module with errors stays loaded, and every
    /// import of it fails: the errors are reported once, when it is loaded.
    pub(crate) fn import(&self, path: &Path) -> RunResult<DefId> {
        let module = match self.world.imported(path) {
            Some(module) => module,
            None => {
                let import = self.world.import(path).map_err(|error| {
                    RuntimeError::of_kind(
                        RuntimeErrorKind::Import,
                        format!("couldn't import `{}`: {error}", path.display()),
                    )
                })?;
                if !import.diags.is_empty() {
                    if import.newly_loaded {
                        lock(&self.diags).extend(import.diags);
                    }
                    return Err(RuntimeError::of_kind(
                        RuntimeErrorKind::Import,
                        format!("couldn't import `{}` because it has errors", path.display()),
                    ));
                }
                import.module
            }
        };
        Ok(self.program().resolutions().module_defs[module.0])
    }
}
