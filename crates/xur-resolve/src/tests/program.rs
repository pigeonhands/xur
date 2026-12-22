use std::path::Path;

use xur_span::MemoryFileLoader;

use super::{TEST_PRELUDE, natives, resolve_files};
use crate::{ModuleIdx, Program, Res};

const FILES: &[(&str, &str)] = &[
    (
        "main.xur",
        "const shapes = std::import(\"lib/shapes.xur\");",
    ),
    ("lib/shapes.xur", "pub fn area() {}"),
    (
        "lib/plugin.xur",
        "const shapes = std::import(\"shapes.xur\");\npub fn run() { shapes::area() }",
    ),
    ("lib/broken.xur", "fn f() { nope }"),
];

fn load() -> Program {
    let (program, diags) = Program::load(
        Path::new("main.xur"),
        Box::new(MemoryFileLoader::new(FILES.iter().copied())),
        Box::new(natives()),
        Some(TEST_PRELUDE),
    )
    .unwrap();
    assert!(diags.is_empty(), "{diags:#?}");
    program
}

#[test]
fn importing_a_loaded_module_returns_it() {
    let mut program = load();
    assert_eq!(
        program.loaded(Path::new("lib/shapes.xur")),
        Some(ModuleIdx(2))
    );
    let import = program.import(Path::new("lib/./shapes.xur")).unwrap();
    assert!(import.diags.is_empty());
    assert!(!import.newly_loaded);
    assert_eq!(program.krate.module(import.module).name.as_str(), "shapes");
    assert_eq!(program.krate.modules.len(), 3);
}

#[test]
fn imports_load_and_resolve_new_modules() {
    let mut program = load();
    let defs_before = program
        .resolutions()
        .defs
        .lineage(program.resolutions().module_defs[1]);
    assert_eq!(program.loaded(Path::new("lib/plugin.xur")), None);
    let import = program.import(Path::new("lib/plugin.xur")).unwrap();
    assert!(import.diags.is_empty(), "{:#?}", import.diags);
    assert!(import.newly_loaded);
    assert_eq!(
        program.loaded(Path::new("lib/plugin.xur")),
        Some(import.module)
    );
    assert_eq!(program.krate.module(import.module).name.as_str(), "plugin");
    // The plugin's own import of `shapes` reuses the loaded module.
    assert_eq!(program.krate.modules.len(), 4);
    // Earlier definitions are untouched.
    let resolutions = program.resolutions();
    assert_eq!(
        resolutions.defs.lineage(resolutions.module_defs[1]),
        defs_before
    );

    let resolved_area = resolutions
        .res
        .values()
        .any(|res| matches!(res, Res::Def(_, def) if resolutions.def_path(*def) == "shapes::area"));
    assert!(resolved_area);
}

#[test]
fn imported_modules_report_their_own_errors() {
    let mut program = load();
    let import = program.import(Path::new("lib/broken.xur")).unwrap();
    let messages: Vec<_> = import.diags.iter().map(|d| d.message.as_str()).collect();
    assert_eq!(messages, ["cannot find value `nope` in this scope"]);
}

#[test]
fn importing_a_broken_module_again_reports_its_errors_again() {
    let mut program = load();
    let first = program.import(Path::new("lib/broken.xur")).unwrap();
    assert!(first.newly_loaded);
    let again = program.import(Path::new("lib/broken.xur")).unwrap();
    assert!(!again.newly_loaded);
    assert_eq!(again.module, first.module);
    assert_eq!(again.diags, first.diags);
    assert_eq!(again.diags.len(), 1);
    // Modules without errors are unaffected.
    assert!(
        program
            .import(Path::new("lib/shapes.xur"))
            .unwrap()
            .diags
            .is_empty()
    );
}

#[test]
fn errors_of_a_module_are_reported_through_its_importers() {
    let files = [
        ("main.xur", "fn main() {}"),
        (
            "uses_broken.xur",
            "const b = std::import(\"broken.xur\");\npub fn f() {}",
        ),
        ("broken.xur", "fn f() { nope }"),
        ("also_uses.xur", "const b = std::import(\"broken.xur\");"),
        ("fine.xur", "pub fn g() {}"),
    ];
    let (mut program, diags) = Program::load(
        Path::new("main.xur"),
        Box::new(MemoryFileLoader::new(files)),
        Box::new(natives()),
        Some(TEST_PRELUDE),
    )
    .unwrap();
    assert!(diags.is_empty(), "{diags:#?}");
    let messages = |import: &crate::Import| -> Vec<String> {
        import.diags.iter().map(|d| d.message.clone()).collect()
    };
    let expected = ["cannot find value `nope` in this scope"];
    assert_eq!(
        messages(&program.import(Path::new("uses_broken.xur")).unwrap()),
        expected
    );
    assert_eq!(
        messages(&program.import(Path::new("uses_broken.xur")).unwrap()),
        expected
    );
    assert_eq!(
        messages(&program.import(Path::new("broken.xur")).unwrap()),
        expected
    );
    // A module loaded later that imports the already loaded broken one.
    let also = program.import(Path::new("also_uses.xur")).unwrap();
    assert!(also.newly_loaded);
    assert_eq!(
        messages(&program.import(Path::new("also_uses.xur")).unwrap()),
        expected
    );
    assert!(
        program
            .import(Path::new("fine.xur"))
            .unwrap()
            .diags
            .is_empty()
    );
}

#[test]
fn errors_in_the_root_programs_modules_are_remembered_too() {
    let files = [
        ("main.xur", "const b = std::import(\"broken.xur\");"),
        ("broken.xur", "fn f() { nope }"),
    ];
    let (mut program, diags) = Program::load(
        Path::new("main.xur"),
        Box::new(MemoryFileLoader::new(files)),
        Box::new(natives()),
        Some(TEST_PRELUDE),
    )
    .unwrap();
    assert_eq!(diags.len(), 1);
    let import = program.import(Path::new("broken.xur")).unwrap();
    assert!(!import.newly_loaded);
    assert_eq!(import.diags, diags);
}

#[test]
fn a_directory_is_imported_as_its_lib_file_whatever_the_loader() {
    let files = [
        (
            "main.xur",
            "const p = std::import(\"plugins/first\");\nfn main() { p::run() }",
        ),
        ("plugins/first/lib.xur", "pub fn run() {}"),
        ("plugins/second/lib.xur", "pub fn run() {}"),
    ];
    let (mut program, diags) = Program::load(
        Path::new("main.xur"),
        Box::new(MemoryFileLoader::new(files)),
        Box::new(natives()),
        Some(TEST_PRELUDE),
    )
    .unwrap();
    assert!(diags.is_empty(), "{diags:#?}");
    assert_eq!(
        program.krate.modules[2].path,
        Path::new("plugins/first/lib.xur")
    );
    assert_eq!(program.krate.modules[2].name.as_str(), "first");

    assert_eq!(
        program.module_file(Path::new("plugins/./second")),
        Path::new("plugins/second/lib.xur")
    );
    let second = program.import(Path::new("plugins/second")).unwrap();
    assert!(second.newly_loaded && second.diags.is_empty());
    assert_eq!(
        program.loaded(Path::new("plugins/second")),
        Some(second.module)
    );
    assert_eq!(
        program.loaded(Path::new("plugins/second/lib.xur")),
        Some(second.module)
    );
}

#[test]
fn importing_a_missing_file_fails() {
    let mut program = load();
    assert!(program.import(Path::new("missing.xur")).is_err());
}

#[test]
fn missing_root_fails() {
    assert!(
        Program::load(
            Path::new("nope.xur"),
            Box::new(MemoryFileLoader::new(FILES.iter().copied())),
            Box::new(natives()),
            Some(TEST_PRELUDE),
        )
        .is_err()
    );
    // A program whose root exists loads, whatever its imports.
    resolve_files(FILES).assert_no_errors();
}

/// Provides `lazy` with one function, counting how often it is expanded.
#[derive(Default)]
struct LazyNatives {
    expansions: std::sync::Arc<std::sync::atomic::AtomicUsize>,
}

impl crate::NativeProvider for LazyNatives {
    fn modules(&self) -> Vec<crate::NativeModule> {
        let mut modules = natives();
        modules.push(crate::NativeModule {
            name: "lazy".to_owned(),
            lazy: true,
            ..Default::default()
        });
        modules
    }

    fn expand(&self, path: &[String]) -> crate::NativeModule {
        assert_eq!(path, ["lazy"]);
        self.expansions
            .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        crate::NativeModule {
            name: "lazy".to_owned(),
            functions: vec![crate::NativeFnDecl {
                name: "f".to_owned(),
                id: crate::NativeFnId(0),
                param_names: Vec::new(),
            }],
            ..Default::default()
        }
    }
}

fn load_lazy(src: &str) -> (usize, Vec<String>) {
    let natives = LazyNatives::default();
    let expansions = natives.expansions.clone();
    let loader = MemoryFileLoader::new([("main.xur", src)]);
    let (_, diags) = Program::load(
        Path::new("main.xur"),
        Box::new(loader),
        Box::new(natives),
        Some(TEST_PRELUDE),
    )
    .unwrap();
    let messages = diags.into_iter().map(|d| d.message).collect();
    (
        expansions.load(std::sync::atomic::Ordering::SeqCst),
        messages,
    )
}

#[test]
fn lazy_native_modules_are_expanded_once_when_used() {
    assert_eq!(load_lazy("fn main() {}"), (0, vec![]));
    assert_eq!(
        load_lazy("fn main() { lazy::f(); lazy::f(); }"),
        (1, vec![])
    );
    assert_eq!(
        load_lazy("fn main() { lazy::g(); }"),
        (1, vec!["cannot find value `g` in module `lazy`".to_owned()])
    );
}

/// Native modules plus a macro `gen::twin` that counts its expansions and
/// adds `fn <name>_twin() {}` beside the struct it is written on.
struct CountingMacros {
    modules: Vec<crate::NativeModule>,
    expansions: std::sync::Arc<std::sync::atomic::AtomicUsize>,
}

struct Twin(std::sync::Arc<std::sync::atomic::AtomicUsize>);

impl crate::macros::MacroExpander for Twin {
    fn expand(
        &self,
        trigger: &crate::macros::MacroTrigger,
    ) -> Result<String, crate::macros::MacroError> {
        self.0.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let crate::macros::TriggerKind::Struct { name, .. } = &trigger.kind else {
            unreachable!("only written on structs here");
        };
        Ok(format!("pub fn {name}_twin() {{}}"))
    }
}

impl crate::NativeProvider for CountingMacros {
    fn modules(&self) -> Vec<crate::NativeModule> {
        self.modules.clone()
    }

    fn expand(&self, path: &[String]) -> crate::NativeModule {
        self.modules.expand(path)
    }

    fn macro_expander(
        &self,
        path: &[&str],
    ) -> Option<std::sync::Arc<dyn crate::macros::MacroExpander>> {
        (path == ["gen", "twin"]).then(|| {
            std::sync::Arc::new(Twin(std::sync::Arc::clone(&self.expansions)))
                as std::sync::Arc<dyn crate::macros::MacroExpander>
        })
    }
}

#[test]
fn macros_expand_once_per_module_however_many_imports_follow() {
    let expansions = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let files = [
        ("main.xur", "#[gen::twin] struct A;\nfn f() { A_twin() }"),
        ("b.xur", "#[gen::twin] struct B;\npub fn g() { B_twin() }"),
        ("c.xur", "pub fn h() {}"),
    ];
    let (mut program, diags) = Program::load(
        Path::new("main.xur"),
        Box::new(MemoryFileLoader::new(files)),
        Box::new(CountingMacros {
            modules: natives(),
            expansions: std::sync::Arc::clone(&expansions),
        }),
        Some(TEST_PRELUDE),
    )
    .unwrap();
    assert!(diags.is_empty(), "{diags:#?}");
    let count = || expansions.load(std::sync::atomic::Ordering::Relaxed);
    assert_eq!(count(), 1);

    let import = program.import(Path::new("b.xur")).unwrap();
    assert!(import.diags.is_empty(), "{:#?}", import.diags);
    assert_eq!(count(), 2);

    program.import(Path::new("c.xur")).unwrap();
    let (_, diags) = program.import_source("<line>", "fn later() {}");
    assert!(diags.is_empty(), "{diags:#?}");
    assert_eq!(count(), 2);
    // Each module still has exactly its own generated function.
    let fns = |index: usize| program.krate.modules[index].ast.items.len();
    assert_eq!((fns(1), fns(2)), (3, 3));
}

#[test]
fn syntax_trees_are_freed_with_the_program_and_its_index() {
    let mut program = load();
    program.import(Path::new("lib/plugin.xur")).unwrap();
    let trees: Vec<_> = program
        .krate
        .modules
        .iter()
        .map(|module| std::sync::Arc::downgrade(&module.ast))
        .collect();
    let items = crate::ItemIndex::new(&program);
    let area = program
        .resolutions()
        .lookup(
            program.resolutions().module_defs[2],
            crate::Namespace::Value,
            xur_span::Symbol::intern("area"),
        )
        .and_then(|res| match res {
            Res::Def(_, def) => Some(def),
            _ => None,
        })
        .expect("`area` is defined");

    // The index keeps the trees alive on its own.
    drop(program);
    assert!(
        matches!(items.get(area), Some(crate::ItemRef::Fn { item, .. }) if item.ident.name.as_str() == "area")
    );
    assert!(trees.iter().all(|tree| tree.upgrade().is_some()));

    drop(items);
    assert!(trees.iter().all(|tree| tree.upgrade().is_none()));
}

/// Native modules plus enum built-ins, recording each request for them.
struct CountingEnumBuiltins {
    modules: Vec<crate::NativeModule>,
    requests: std::sync::Arc<std::sync::Mutex<Vec<crate::DefId>>>,
}

impl crate::NativeProvider for CountingEnumBuiltins {
    fn modules(&self) -> Vec<crate::NativeModule> {
        self.modules.clone()
    }

    fn expand(&self, path: &[String]) -> crate::NativeModule {
        self.modules.expand(path)
    }

    fn register_enum_builtins(&self, enum_def: crate::DefId) -> Vec<crate::NativeFnDecl> {
        let mut requests = self.requests.lock().unwrap();
        requests.push(enum_def);
        vec![crate::NativeFnDecl {
            name: "values".to_owned(),
            id: crate::NativeFnId(1000 + requests.len() as u32),
            param_names: Vec::new(),
        }]
    }
}

#[test]
fn enum_builtins_are_requested_once_per_enum() {
    let requests = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
    let files = [
        (
            "main.xur",
            "enum A { X }\nfn f() { enum Inner { Y } A::values(); }",
        ),
        ("b.xur", "pub enum B { Z }\npub fn g() { B::values() }"),
        ("c.xur", "pub fn h() {}"),
    ];
    let (mut program, diags) = Program::load(
        Path::new("main.xur"),
        Box::new(MemoryFileLoader::new(files)),
        Box::new(CountingEnumBuiltins {
            modules: natives(),
            requests: std::sync::Arc::clone(&requests),
        }),
        Some(TEST_PRELUDE),
    )
    .unwrap();
    assert!(diags.is_empty(), "{diags:#?}");
    let requested = |program: &Program| {
        let resolutions = program.resolutions();
        let mut names: Vec<_> = requests
            .lock()
            .unwrap()
            .iter()
            .map(|&def| resolutions.def_path(def))
            .collect();
        names.sort();
        names
    };
    // The prelude's two enums, the native enum `geo::Machine`, and `main`'s.
    let after_load = ["A", "Inner", "Option", "Result", "geo::Machine"];
    assert_eq!(requested(&program), after_load);

    assert!(program.import(Path::new("b.xur")).unwrap().diags.is_empty());
    assert!(program.import(Path::new("c.xur")).unwrap().diags.is_empty());
    let _ = program.import_source("<line>", "fn later() {}");
    let mut expected = after_load.to_vec();
    expected.push("b::B");
    expected.sort();
    assert_eq!(requested(&program), expected);
}

#[test]
fn a_list_of_native_modules_expands_a_lazy_one_to_its_contents() {
    use crate::NativeProvider;
    let function = crate::NativeFnDecl {
        name: "f".to_owned(),
        id: crate::NativeFnId(0),
        param_names: Vec::new(),
    };
    let modules = vec![crate::NativeModule {
        name: "outer".to_owned(),
        modules: vec![crate::NativeModule {
            name: "inner".to_owned(),
            lazy: true,
            functions: vec![function],
            ..Default::default()
        }],
        ..Default::default()
    }];
    let inner = modules.expand(&["outer".to_owned(), "inner".to_owned()]);
    assert_eq!((inner.name.as_str(), inner.lazy), ("inner", false));
    assert_eq!(inner.functions.len(), 1);
    let missing = modules.expand(&["outer".to_owned(), "nope".to_owned()]);
    assert!(missing.functions.is_empty() && missing.modules.is_empty());

    let loader = MemoryFileLoader::new([("main.xur", "fn main() { outer::inner::f(); }")]);
    let (_, diags) = Program::load(
        Path::new("main.xur"),
        Box::new(loader),
        Box::new(modules),
        Some(TEST_PRELUDE),
    )
    .unwrap();
    assert!(diags.is_empty(), "{diags:#?}");
}

#[test]
fn programs_loaded_with_one_cache_share_the_parsed_prelude() {
    use std::sync::Arc;
    let cache = crate::ParseCache::new();
    let load = |src: &str, prelude: &str| {
        Program::load_with_cache(
            Path::new("main.xur"),
            Box::new(MemoryFileLoader::new([("main.xur", src)])),
            Box::new(natives()),
            Some(prelude),
            &cache,
        )
        .unwrap()
    };
    let prelude_of = |program: &Program| {
        let prelude = program.krate.prelude.unwrap();
        Arc::clone(&program.krate.module(prelude).ast)
    };
    let src = "fn f(x: Option<u32>) -> u32 { match x { Some(n) => n, None => 0 } }";

    let (first, diags) = load(src, TEST_PRELUDE);
    assert!(diags.is_empty(), "{diags:#?}");
    let (second, diags) = load("fn g() -> Result<u32> { Ok(1) }", TEST_PRELUDE);
    assert!(diags.is_empty(), "{diags:#?}");
    assert!(Arc::ptr_eq(&prelude_of(&first), &prelude_of(&second)));

    // A program loaded from the cache is the program loaded without it.
    let (plain, _) = Program::load(
        Path::new("main.xur"),
        Box::new(MemoryFileLoader::new([("main.xur", src)])),
        Box::new(natives()),
        Some(TEST_PRELUDE),
    )
    .unwrap();
    let (cached, _) = load(src, TEST_PRELUDE);
    assert!(Arc::ptr_eq(&prelude_of(&first), &prelude_of(&cached)));
    assert!(!Arc::ptr_eq(&prelude_of(&plain), &prelude_of(&cached)));
    let root = |program: &Program| Arc::clone(&program.krate.module(program.krate.root).ast);
    assert_eq!(root(&plain), root(&cached));
    assert_eq!(prelude_of(&plain), prelude_of(&cached));
    let resolved = |program: &Program| {
        let resolutions = program.resolutions();
        let mut all: Vec<_> = resolutions
            .res
            .iter()
            .map(|(id, res)| {
                let res = resolutions.describe(*res, &program.krate.source_map);
                (*id, res)
            })
            .collect();
        all.sort();
        all
    };
    assert_eq!(resolved(&plain), resolved(&cached));

    // Another prelude text is parsed for itself, errors and all, and its
    // errors are reported to each program that uses it.
    let broken = format!("{TEST_PRELUDE}\nfn broken( {{}}");
    let (third, diags) = load("fn main() {}", &broken);
    assert_eq!(diags.len(), 1, "{diags:#?}");
    assert!(!Arc::ptr_eq(&prelude_of(&first), &prelude_of(&third)));
    let (fourth, again) = load("fn main() {}", &broken);
    assert_eq!(again, diags);
    assert!(Arc::ptr_eq(&prelude_of(&third), &prelude_of(&fourth)));
}
