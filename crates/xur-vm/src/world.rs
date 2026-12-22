//! The program a VM runs and the index of its items, behind one lock.
//!
//! Every thread of a program reads these constantly, and an import (or a
//! REPL line) changes them. They share one lock, so there is one order to
//! take it in, and reads are recursive: code that holds the lock for
//! reading may call code that takes it again, even while an import waits
//! to write. The one thing a reader must not do while it holds the lock
//! is change the program, which waits for every reader, itself included.

use std::collections::HashSet;
use std::io;
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};

use parking_lot::{MappedRwLockReadGuard, RwLock, RwLockReadGuard};
use xur_errors::Diag;
use xur_resolve::{Import, ItemIndex, ModuleIdx, Program};

/// The program and what is derived from it as it grows.
pub(crate) struct World {
    pub(crate) program: Program,
    /// The syntax behind each definition of `program`. Updated with it.
    pub(crate) items: ItemIndex,
    /// The modules imported at run time and found free of errors, which a
    /// later import of the same file can return without changing anything.
    error_free: HashSet<ModuleIdx>,
}

/// A [`World`] that many threads read and an import changes.
pub(crate) struct WorldLock {
    world: RwLock<World>,
    /// Counts the changes to the program. Bumped while the lock is held for
    /// writing, so a reader that sees a count has the program of that count
    /// or a later one, never an earlier one.
    epoch: AtomicU64,
}

impl WorldLock {
    pub(crate) fn new(program: Program) -> Self {
        let items = ItemIndex::new(&program);
        Self {
            world: RwLock::new(World {
                program,
                items,
                error_free: HashSet::new(),
            }),
            epoch: AtomicU64::new(0),
        }
    }

    /// Reads the program and its items.
    pub(crate) fn read(&self) -> RwLockReadGuard<'_, World> {
        self.world.read_recursive()
    }

    /// Reads the program.
    pub(crate) fn program(&self) -> MappedRwLockReadGuard<'_, Program> {
        RwLockReadGuard::map(self.read(), |world| &world.program)
    }

    /// Reads the index of the program's items.
    pub(crate) fn items(&self) -> MappedRwLockReadGuard<'_, ItemIndex> {
        RwLockReadGuard::map(self.read(), |world| &world.items)
    }

    /// How many times the program has changed, for telling whether
    /// something derived from it may be stale.
    pub(crate) fn epoch(&self) -> u64 {
        self.epoch.load(Ordering::Acquire)
    }

    /// The module loaded from the file `path`, if it has been imported
    /// before and had no errors: the answer to importing it again, found
    /// without changing (or waiting to change) the program.
    pub(crate) fn imported(&self, path: &Path) -> Option<ModuleIdx> {
        let world = self.read();
        let module = world.program.loaded(path)?;
        world.error_free.contains(&module).then_some(module)
    }

    /// Imports the file `path` into the program, loading it unless it is
    /// loaded already.
    pub(crate) fn import(&self, path: &Path) -> io::Result<Import> {
        let mut world = self.world.write();
        let world = &mut *world;
        let import = world.program.import(path)?;
        if import.diags.is_empty() {
            world.error_free.insert(import.module);
        }
        if import.newly_loaded {
            world.items.update(&world.program);
            self.epoch.fetch_add(1, Ordering::Release);
        }
        Ok(import)
    }

    /// Adds `source` to the program as a new module named `name`.
    pub(crate) fn add_source(&self, name: &str, source: &str) -> (ModuleIdx, Vec<Diag>) {
        let mut world = self.world.write();
        let world = &mut *world;
        let added = world.program.import_source(name, source);
        world.items.update(&world.program);
        self.epoch.fetch_add(1, Ordering::Release);
        added
    }

    /// Puts the top-level definitions of `module` in scope everywhere.
    pub(crate) fn promote_to_prelude(&self, module: ModuleIdx) {
        let mut world = self.world.write();
        world.program.promote_to_prelude(module);
        self.epoch.fetch_add(1, Ordering::Release);
    }
}
