//! `use` declarations that name script files, and `as` renames.

use std::path::Path;

use xur_ast::{ItemKind, UseTree};
use xur_errors::Diag;
use xur_span::MemoryFileLoader;

use super::{TEST_PRELUDE, natives, resolve_files, resolve_src};
use crate::{DefKind, LoadOptions, ModuleIdx, Program, Res, UseFile};

const SHAPES: &str = "pub enum Shape { Circle(f64) Square(f64) }\nfn helper() {}\npub fn area() {}";

/// Loads the program rooted at the first of `files`, keeping the whole
/// diagnostics.
fn load(files: &[(&str, &str)]) -> (Program, Vec<Diag>) {
    Program::load(
        Path::new(files[0].0),
        Box::new(MemoryFileLoader::new(files.iter().copied())),
        Box::new(natives()),
        Some(TEST_PRELUDE),
    )
    .expect("root exists")
}

/// The file of each loaded module but the prelude, in load order.
fn files_of(program: &Program) -> Vec<&str> {
    program.krate.modules[1..]
        .iter()
        .map(|module| module.path.to_str().unwrap())
        .collect()
}

/// The `use` trees of module `module`, in source order.
fn use_trees(program: &Program, module: ModuleIdx) -> Vec<&UseTree> {
    program
        .krate
        .module(module)
        .ast
        .items
        .iter()
        .filter_map(|item| match &item.kind {
            ItemKind::Use(trees) => Some(trees),
            _ => None,
        })
        .flatten()
        .collect()
}

/// The text a span of `program` covers.
fn text(program: &Program, span: xur_span::Span) -> &str {
    program.krate.source_map.slice(span)
}

#[test]
fn a_file_is_bound_as_a_module() {
    let resolved = resolve_files(&[
        (
            "main.xur",
            "use ::shapes;\nfn main() { shapes::area(); let m = shapes; }",
        ),
        ("shapes.xur", SHAPES),
    ]);
    resolved.assert_no_errors();
    assert_eq!(resolved.res_of("shapes"), "module shapes");
    assert_eq!(resolved.res_of("shapes::area"), "function shapes::area");
    // The name is a value too.
    assert_eq!(resolved.res_of_nth("shapes", 1), "module shapes");
}

#[test]
fn use_and_import_of_one_file_give_one_module() {
    let (program, diags) = load(&[
        (
            "src/main.xur",
            "use ::lib::shapes;\n\
             const imported = std::import(\"./lib/../lib/shapes.xur\");\n\
             use self::lib::shapes as again;\n\
             use ::lib::deep::inner;",
        ),
        ("src/lib/shapes.xur", SHAPES),
        (
            "src/lib/deep/inner.xur",
            // From a nested file `::` is still the root file's directory,
            // and `super::super::` reaches it too.
            "use ::lib::shapes;\nuse super::shapes as up;\nuse super::super::main;",
        ),
    ]);
    assert_eq!(diags, []);
    assert_eq!(program.project_root(), Path::new("src"));
    assert_eq!(
        files_of(&program),
        [
            "src/main.xur",
            "src/lib/shapes.xur",
            "src/lib/deep/inner.xur"
        ]
    );
    let shapes = program.module_at(Path::new("src/lib/shapes.xur")).unwrap();
    let main = program.krate.module(program.krate.root);
    assert_eq!(main.imports.values().collect::<Vec<_>>(), [&shapes]);
    let used: Vec<_> = use_trees(&program, program.krate.root)
        .iter()
        .map(|tree| main.uses[&tree.path.id])
        .collect();
    let file = |module, file_segments| UseFile {
        module,
        file_segments,
    };
    let inner = program
        .module_at(Path::new("src/lib/deep/inner.xur"))
        .unwrap();
    assert_eq!(used, [file(shapes, 2), file(shapes, 2), file(inner, 3)]);

    let inner_module = program.krate.module(inner);
    let used: Vec<_> = use_trees(&program, inner)
        .iter()
        .map(|tree| inner_module.uses[&tree.path.id])
        .collect();
    assert_eq!(
        used,
        [
            file(shapes, 2),
            file(shapes, 1),
            file(program.krate.root, 1)
        ]
    );
}

#[test]
fn a_file_wins_over_a_directory_and_a_directory_is_its_lib() {
    let (program, diags) = load(&[
        (
            "main.xur",
            "use ::net;\nuse ::net::get;\nuse ::game;\nuse ::game::map::Tile;\nuse ::game::rules;\n\
             fn main() { net::get(); game::start(); rules::check(); }",
        ),
        ("net.xur", "pub fn get() {}"),
        ("net/get.xur", "pub fn from_the_directory() {}"),
        ("game/lib.xur", "pub fn start() {}"),
        ("game/map/lib.xur", "pub struct Tile { x: u32 }"),
        ("game/rules.xur", "pub fn check() {}"),
    ]);
    assert_eq!(diags, []);
    // `net/get.xur` is never loaded: `net.xur` is the file, `get` its item.
    assert_eq!(
        files_of(&program),
        [
            "main.xur",
            "net.xur",
            "game/lib.xur",
            "game/map/lib.xur",
            "game/rules.xur"
        ]
    );
    let resolutions = program.resolutions();
    let trees = use_trees(&program, program.krate.root);
    let described: Vec<_> = trees
        .iter()
        .map(|tree| {
            resolutions
                .describe(resolutions.res[&tree.path.id], &program.krate.source_map)
                .unwrap()
        })
        .collect();
    assert_eq!(
        described,
        [
            "module net",
            "function net::get",
            // A `lib.xur` is named after its directory.
            "module game",
            "struct map::Tile",
            "module rules",
        ]
    );
}

#[test]
fn self_and_super_start_at_the_importing_file() {
    let resolved = resolve_files(&[
        ("app/main.xur", "use self::ui::panel;\nuse super::shared;"),
        (
            "app/ui/panel.xur",
            "use self::rows;\nuse self::rows::Row;\nuse super::theme;\nuse super::shared;\n\
             use super::super::shared as outer;",
        ),
        ("app/ui/rows.xur", "pub struct Row { y: u32 }"),
        ("app/theme.xur", ""),
        ("app/shared.xur", ""),
        ("shared.xur", ""),
    ]);
    resolved.assert_no_errors();
    assert_eq!(
        files_of(&resolved.program),
        [
            "app/main.xur",
            "app/ui/panel.xur",
            "shared.xur",
            "app/ui/rows.xur",
            "app/theme.xur",
            "app/shared.xur",
        ]
    );
    let panel = resolved
        .program
        .module_at(Path::new("app/ui/panel.xur"))
        .unwrap();
    let panel_module = resolved.program.krate.module(panel);
    let targets: Vec<_> = use_trees(&resolved.program, panel)
        .iter()
        .map(|tree| {
            let used = panel_module.uses[&tree.path.id];
            resolved
                .program
                .krate
                .module(used.module)
                .path
                .to_str()
                .unwrap()
        })
        .collect();
    assert_eq!(
        targets,
        [
            "app/ui/rows.xur",
            "app/ui/rows.xur",
            "app/theme.xur",
            "app/shared.xur",
            "shared.xur"
        ]
    );
    assert_eq!(resolved.res_of("rows::Row"), "struct rows::Row");
}

#[test]
fn groups_and_renames() {
    let resolved = resolve_files(&[
        (
            "main.xur",
            "use ::shapes::{self, Shape, area as surface};\n\
             use ::{ui as draw, shapes as forms};\n\
             use ::shapes::Shape::{Circle, Square as Box};\n\
             fn main() {\n\
                 shapes::area(); surface(); draw::panel(); forms::area();\n\
                 let c = Circle(1.0); let b = Box(2.0);\n\
             }\n\
             fn f(shape: Shape) {}",
        ),
        ("shapes.xur", SHAPES),
        ("ui.xur", "pub fn panel() {}"),
    ]);
    resolved.assert_no_errors();
    assert_eq!(resolved.res_of("surface"), "function shapes::area");
    assert_eq!(resolved.res_of("draw::panel"), "function ui::panel");
    assert_eq!(resolved.res_of("forms::area"), "function shapes::area");
    assert_eq!(resolved.res_of("Box"), "variant shapes::Shape::Square");
    assert_eq!(resolved.res_of_nth("Shape", 1), "enum shapes::Shape");

    // The path's last segment is not bound when it is renamed.
    let renamed = resolve_files(&[
        ("main.xur", "use ::ui as draw;\nfn main() { ui::panel(); }"),
        ("ui.xur", "pub fn panel() {}"),
    ]);
    assert_eq!(
        renamed.errors,
        ["failed to resolve: use of undeclared module `ui`"]
    );
}

#[test]
fn names_in_scope_can_be_renamed() {
    let resolved = resolve_src(
        "use std::io as console;\nuse std::io::{println as say, print};\nuse std::mem::{self as memory};\n\
         fn main() { console::println(\"a\"); say(\"b\"); print(\"c\"); memory::size_of(); }",
    );
    resolved.assert_no_errors();
    assert_eq!(
        resolved.res_of("console::println"),
        "native function std::io::println"
    );
    assert_eq!(resolved.res_of("say"), "native function std::io::println");
    assert_eq!(
        resolved.res_of("memory::size_of"),
        "native function std::mem::size_of"
    );
    // Only the new name is declared.
    assert_eq!(
        resolve_src("use std::io as console;\nfn main() { io::println(\"a\"); }").errors,
        ["failed to resolve: use of undeclared module `io`"]
    );
    // A rename clashes like any other name.
    assert_eq!(
        resolve_src("use std::io as x;\nuse std::mem as x;").errors,
        ["the name `x` is defined multiple times"]
    );
}

#[test]
fn a_missing_file_is_reported_once_on_its_segment() {
    let src = "use ::net::ftp::get;\nuse ::nowhere as gone;\nuse ::net;\n\
               fn main() { get(); gone::f(); let g = gone; net::x(); }";
    let (program, diags) = load(&[("main.xur", src), ("net/http.xur", "")]);
    let reported: Vec<_> = diags
        .iter()
        .map(|diag| (diag.message.as_str(), text(&program, diag.span)))
        .collect();
    // Nothing is said about the uses of the names the failed imports bind.
    assert_eq!(
        reported,
        [
            ("unresolved import `::net::ftp::get`", "ftp"),
            ("unresolved import `::nowhere`", "nowhere"),
            ("unresolved import `::net`", "net"),
        ]
    );
    assert_eq!(
        diags[0].notes,
        ["there is no file `ftp.xur` and no directory `ftp` in `net`"]
    );
    assert_eq!(
        diags[1].notes,
        ["there is no file `nowhere.xur` and no directory `nowhere` in the working directory"]
    );
    assert_eq!(
        diags[2].notes,
        ["the directory `net` in the working directory has no `lib.xur`"]
    );
    assert!(program.krate.module(program.krate.root).uses.is_empty());
    let resolutions = program.resolutions();
    for tree in use_trees(&program, program.krate.root) {
        assert_eq!(resolutions.res[&tree.path.id], Res::Err);
    }
}

#[test]
fn missing_and_private_items_of_a_file() {
    let (program, diags) = load(&[
        (
            "main.xur",
            "use ::shapes::nope;\nuse ::shapes::helper;\nuse ::shapes::Shape::Triangle;\n\
             use ::shapes::area::deeper;\n\
             fn main() { nope(); helper(); }",
        ),
        ("shapes.xur", SHAPES),
    ]);
    let reported: Vec<_> = diags
        .iter()
        .map(|diag| (diag.message.as_str(), text(&program, diag.span)))
        .collect();
    assert_eq!(
        reported,
        [
            ("function `helper` is private", "helper"),
            ("unresolved import `::shapes::nope`", "nope"),
            ("unresolved import `::shapes::Shape::Triangle`", "Triangle"),
            ("cannot find type `area` in module `shapes`", "area"),
        ]
    );
    assert_eq!(diags[1].labels[0].message, "no `nope` in `shapes`");
}

#[test]
fn pub_use_reexports_a_file_and_its_items() {
    let resolved = resolve_files(&[
        (
            "main.xur",
            "use ::api::{Shape, shapes, area as surface};\nuse ::api::shapes::Shape::Circle;\n\
             fn main() { shapes::area(); surface(); }",
        ),
        (
            "api.xur",
            "pub use ::shapes;\npub use ::shapes::{Shape, area};\nuse ::shapes::Shape::Square;",
        ),
        ("shapes.xur", SHAPES),
    ]);
    resolved.assert_no_errors();
    assert_eq!(resolved.res_of("surface"), "function shapes::area");
    assert_eq!(resolved.res_of("shapes::area"), "function shapes::area");
    assert_eq!(
        resolved.res_of("api::shapes::Shape::Circle"),
        "variant shapes::Shape::Circle"
    );

    // Without `pub` the import is private to the file that wrote it.
    let private = resolve_files(&[
        ("main.xur", "use ::api::Square;\nuse ::api::shapes;"),
        ("api.xur", "use ::shapes;\nuse ::shapes::Shape::Square;"),
        ("shapes.xur", SHAPES),
    ]);
    assert_eq!(
        private.errors,
        ["variant `Square` is private", "module `shapes` is private"]
    );
}

#[test]
fn two_files_may_use_each_other() {
    let resolved = resolve_files(&[
        (
            "main.xur",
            "use ::ping::{self, Ping};\nfn main() { ping::send(); }",
        ),
        (
            "ping.xur",
            "use ::pong::{self, Pong};\npub struct Ping { n: u32 }\npub fn send() { pong::reply(); }",
        ),
        (
            "pong.xur",
            "use ::ping::{self, Ping};\nuse ::pong as me;\npub struct Pong { n: u32 }\n\
             pub fn reply() { ping::send(); me::reply(); }",
        ),
    ]);
    resolved.assert_no_errors();
    assert_eq!(
        files_of(&resolved.program),
        ["main.xur", "ping.xur", "pong.xur"]
    );
    assert_eq!(resolved.res_of("pong::reply"), "function pong::reply");
    assert_eq!(resolved.res_of("me::reply"), "function pong::reply");
    let importers = |file: &str| resolved.program.importers_of(Path::new(file));
    assert_eq!(
        importers("ping.xur"),
        [Path::new("main.xur"), Path::new("pong.xur")]
    );
    // A file that uses itself is one of its importers.
    assert_eq!(
        importers("./pong.xur"),
        [Path::new("ping.xur"), Path::new("pong.xur")]
    );
    assert_eq!(importers("main.xur"), Vec::<&Path>::new());
    assert_eq!(importers("unknown.xur"), Vec::<&Path>::new());
}

#[test]
fn importers_include_literal_imports() {
    let (program, diags) = load(&[
        (
            "main.xur",
            "const m = std::import(\"lib/math.xur\");\nuse ::other;",
        ),
        ("other.xur", "use ::lib::math;"),
        ("lib/math.xur", ""),
    ]);
    assert_eq!(diags, []);
    assert_eq!(
        program.importers_of(Path::new("lib/math.xur")),
        [Path::new("main.xur"), Path::new("other.xur")]
    );
    // Unlike `loaded`, `module_at` takes a path for the file it is.
    assert_eq!(program.module_at(Path::new("lib")), None);
    assert!(
        program
            .module_at(Path::new("lib/../lib/math.xur"))
            .is_some()
    );
}

#[test]
fn the_errors_of_a_used_file_are_reported() {
    let files = [
        (
            "main.xur",
            "use ::broken;\nuse ::broken::ok;\nfn main() { ok(); }",
        ),
        ("broken.xur", "pub fn ok() {}\nfn f() { nope }\nfn g( {}"),
        ("plugin.xur", "use ::broken::ok;"),
    ];
    let (mut program, diags) = load(&files);
    let messages: Vec<_> = diags.iter().map(|diag| diag.message.as_str()).collect();
    assert_eq!(messages.len(), 2, "{messages:?}");
    assert!(messages.contains(&"cannot find value `nope` in this scope"));
    // What the file does define is still usable, so nothing else is said.
    let broken = program.module_at(Path::new("broken.xur")).unwrap();
    for diag in &diags {
        let file = program.krate.module(broken).ast.span;
        assert!((file.start..=file.end).contains(&diag.span.start));
    }

    // Importing a module that uses the file reports the file's errors.
    let import = program.import(Path::new("plugin.xur")).unwrap();
    assert!(import.newly_loaded);
    let import = program.import(Path::new("plugin.xur")).unwrap();
    assert!(!import.newly_loaded);
    assert_eq!(import.diags, diags);
}

#[test]
fn a_bare_name_that_is_not_in_scope_says_how_to_load_a_file() {
    let (_, diags) = load(&[
        (
            "main.xur",
            "use proxies;\nuse ui as draw;\nuse catalog::{Card as C};",
        ),
        ("proxies.xur", ""),
    ]);
    let reported: Vec<_> = diags
        .iter()
        .map(|diag| (diag.message.as_str(), diag.notes.clone()))
        .collect();
    assert_eq!(
        reported,
        [
            (
                "unresolved import `proxies`",
                vec!["to load a script file write `use ::proxies;`".to_owned()]
            ),
            (
                "unresolved import `ui`",
                vec!["to load a script file write `use ::ui as draw;`".to_owned()]
            ),
            (
                "failed to resolve: use of undeclared module `catalog`",
                vec!["to load a script file write `use ::catalog::Card as C;`".to_owned()]
            ),
        ]
    );
}

#[test]
fn every_segment_of_a_use_path_has_a_resolution() {
    let (program, diags) = load(&[
        (
            "main.xur",
            "use std::io::println as say;\nuse ::lib::shapes::Shape::Circle;\nuse ::lib::shapes;\n\
             use ::lib::shapes::nope;\nuse ::gone::x;\nuse std;",
        ),
        ("lib/shapes.xur", SHAPES),
    ]);
    assert_eq!(diags.len(), 2);
    let resolutions = program.resolutions();
    let trees = use_trees(&program, program.krate.root);
    let segments = |tree: &UseTree| -> Vec<String> {
        (0..tree.path.segments.len())
            .map(
                |segment| match resolutions.use_segment_res(tree.path.id, segment) {
                    Some(res) => resolutions
                        .describe(res, &program.krate.source_map)
                        .unwrap(),
                    None => "-".to_owned(),
                },
            )
            .collect()
    };
    assert_eq!(
        segments(trees[0]),
        [
            "module std",
            "module std::io",
            "native function std::io::println"
        ]
    );
    // `lib` is a directory: it names nothing. `shapes` is the file.
    assert_eq!(
        segments(trees[1]),
        [
            "-",
            "module shapes",
            "enum shapes::Shape",
            "variant shapes::Shape::Circle"
        ]
    );
    assert_eq!(segments(trees[2]), ["-", "module shapes"]);
    // The file of a path whose item is missing is still known.
    assert_eq!(segments(trees[3]), ["-", "module shapes", "-"]);
    assert_eq!(segments(trees[4]), ["-", "-"]);
    assert_eq!(segments(trees[5]), ["module std"]);

    let shapes = program.module_at(Path::new("lib/shapes.xur")).unwrap();
    assert_eq!(
        resolutions.use_segment_res(trees[2].path.id, 1),
        Some(Res::Def(DefKind::Mod, resolutions.module_defs[shapes.0]))
    );
    // Past the path's end, and for a node that is no `use` path.
    assert_eq!(resolutions.use_segment_res(trees[2].path.id, 2), None);
    let main_item = program.krate.module(program.krate.root).ast.items[0].id;
    assert_eq!(resolutions.use_segment_res(main_item, 0), None);
}

#[test]
fn a_module_imported_later_shares_the_project_root() {
    let files = [
        ("app/main.xur", "fn main() {}"),
        ("app/shared.xur", "pub fn tool() {}"),
        (
            "app/plugins/first.xur",
            "use ::shared;\nuse self::second;\npub fn run() { shared::tool(); second::run(); }",
        ),
        ("app/plugins/second.xur", "pub fn run() {}"),
        ("app/plugins/shared.xur", "pub fn not_this_one() {}"),
    ];
    let (mut program, diags) = load(&files);
    assert_eq!(diags, []);
    let import = program.import(Path::new("app/plugins/first.xur")).unwrap();
    assert_eq!(import.diags, []);
    assert_eq!(program.project_root(), Path::new("app"));
    assert_eq!(
        files_of(&program),
        [
            "app/main.xur",
            "app/plugins/first.xur",
            "app/shared.xur",
            "app/plugins/second.xur"
        ]
    );
}

#[test]
fn the_project_root_can_be_given() {
    let files = [
        ("game/ui/panel.xur", "use ::proxies;\nuse self::rows;"),
        ("game/ui/rows.xur", ""),
        ("game/proxies.xur", ""),
    ];
    let load_with_root = |project_root| {
        let options = LoadOptions {
            prelude: Some(TEST_PRELUDE),
            project_root,
            ..LoadOptions::default()
        };
        Program::load_with_options(
            Path::new("game/ui/panel.xur"),
            Box::new(MemoryFileLoader::new(files.iter().copied())),
            Box::new(natives()),
            options,
        )
        .unwrap()
    };
    // By default the root file's directory, where there is no `proxies`.
    let (program, diags) = load_with_root(None);
    assert_eq!(program.project_root(), Path::new("game/ui"));
    assert_eq!(diags.len(), 1);
    assert_eq!(diags[0].message, "unresolved import `::proxies`");

    let (program, diags) = load_with_root(Some(Path::new("./game/")));
    assert_eq!(diags, []);
    assert_eq!(program.project_root(), Path::new("game"));
    assert_eq!(
        files_of(&program),
        ["game/ui/panel.xur", "game/proxies.xur", "game/ui/rows.xur"]
    );
    assert!(program.file_loader().is_file(Path::new("game/proxies.xur")));
}

#[test]
fn a_file_in_the_working_directory_has_it_as_its_root() {
    let (program, diags) = load(&[("main.xur", "use ::helpers;"), ("helpers.xur", "")]);
    assert_eq!(diags, []);
    assert_eq!(program.project_root(), Path::new(""));
}

#[test]
fn use_of_a_file_is_only_allowed_at_the_top_level() {
    let resolved = resolve_files(&[
        ("main.xur", "fn main() { use ::helpers; }"),
        ("helpers.xur", ""),
    ]);
    assert_eq!(
        resolved.errors,
        ["`use` is only allowed at the top level of a module"]
    );
    // A file named only there is not loaded.
    assert_eq!(files_of(&resolved.program), ["main.xur"]);
}

/// Natives with a macro `std::helpers` that generates `use ::helpers;`.
struct GeneratesUse(Vec<crate::NativeModule>);

impl crate::NativeProvider for GeneratesUse {
    fn modules(&self) -> Vec<crate::NativeModule> {
        self.0.modules()
    }

    fn expand(&self, path: &[String]) -> crate::NativeModule {
        self.0.expand(path)
    }

    fn macro_expander(
        &self,
        path: &[&str],
    ) -> Option<std::sync::Arc<dyn crate::macros::MacroExpander>> {
        struct Expander;
        impl crate::macros::MacroExpander for Expander {
            fn expand(
                &self,
                _trigger: &crate::macros::MacroTrigger,
            ) -> Result<String, crate::macros::MacroError> {
                Ok("use ::helpers;".to_owned())
            }
        }
        (path == ["std", "helpers"]).then(|| std::sync::Arc::new(Expander) as _)
    }
}

#[test]
fn a_generated_use_of_a_file_is_an_error() {
    let files = [
        (
            "main.xur",
            "#[std::helpers]\nstruct S { x: u32 }\nfn main() { helpers::f(); }",
        ),
        ("helpers.xur", "pub fn f() {}"),
    ];
    let (program, diags) = Program::load(
        Path::new("main.xur"),
        Box::new(MemoryFileLoader::new(files.iter().copied())),
        Box::new(GeneratesUse(natives())),
        Some(TEST_PRELUDE),
    )
    .unwrap();
    let messages: Vec<_> = diags.iter().map(|diag| diag.message.as_str()).collect();
    assert_eq!(
        messages,
        ["a `use` of a script file cannot be generated by a macro"]
    );
    assert_eq!(files_of(&program), ["main.xur"]);
}
