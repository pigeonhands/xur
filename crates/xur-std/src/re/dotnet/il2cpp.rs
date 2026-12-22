//! `std::re::dotnet::il2cpp`: read Unity Il2Cpp games with
//! [hao-il2cpp](https://docs.rs/hao-il2cpp).
//!
//! `il2cpp::open(path)` opens a game folder and gives access to every type,
//! field and method through `TypeView`, `FieldView` and `MethodView`.
//!
//! ```text
//! let game = std::re::dotnet::il2cpp::open("path/to/game")?;
//! for ty in game.types() {
//!     io::println("{}", ty.full_name());
//! }
//! game.write_assemblies("out")?;
//! ```

use std::sync::{Arc, Mutex};

use facet::Facet;
use hao::dotnet::entries::ConstantValue;
use hao_il2cpp::{FieldView, Game, MethodView, ParameterView, PropertyView, TypeView};
use xur_runtime::registry::ModuleBuilder;
use xur_runtime::{Registry, XurStr};

use crate::error_text;

// ---------------------------------------------------------------------------
// Opaque wrappers — Game owns its data; views borrow it with lifetimes that
// can't survive as Xur values, so we Arc the Game and clone into each view.
// ---------------------------------------------------------------------------

#[derive(Facet, Clone)]
#[facet(opaque)]
struct Il2CppGame(Arc<Game>);

impl std::fmt::Display for Il2CppGame {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Game")
    }
}

#[derive(Facet, Clone)]
#[facet(opaque)]
struct Il2CppTypeView {
    game: Arc<Game>,
    index: i32,
}

impl std::fmt::Display for Il2CppTypeView {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let name = self
            .game
            .types()
            .find(|t| t.index() == self.index)
            .map(|t| t.full_name())
            .unwrap_or_default();
        write!(f, "TypeView({})", name)
    }
}

#[derive(Facet, Clone)]
#[facet(opaque)]
struct Il2CppFieldInfo {
    name: String,
    type_name: String,
    is_static: bool,
    special_name: Option<String>,
    constant: Option<ConstantValue>,
}

impl std::fmt::Display for Il2CppFieldInfo {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        if self.is_static {
            write!(f, "static ")?;
        }
        write!(f, "{} {}", self.type_name, self.name)
    }
}

#[derive(Facet, Clone)]
#[facet(opaque)]
struct Il2CppMethodInfo {
    name: String,
    return_type: String,
    parameters: Vec<(String, String)>,
    is_static: bool,
    code_address: Option<u64>,
}

impl std::fmt::Display for Il2CppMethodInfo {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        if self.is_static {
            write!(f, "static ")?;
        }
        let params: Vec<String> = self
            .parameters
            .iter()
            .map(|(ty, name)| format!("{ty} {name}"))
            .collect();
        write!(
            f,
            "{} {}({})",
            self.return_type,
            self.name,
            params.join(", ")
        )
    }
}

// ---------------------------------------------------------------------------
// Snapshot helpers — extract owned data from borrowed views
// ---------------------------------------------------------------------------
/// A property of a type: its name and accessors, snapshotted like a method.
#[derive(Facet, Clone)]
#[facet(opaque)]
struct Il2CppPropertyInfo {
    name: String,
    getter: Option<Il2CppMethodInfo>,
    setter: Option<Il2CppMethodInfo>,
}

impl std::fmt::Display for Il2CppPropertyInfo {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let ty = self
            .getter
            .as_ref()
            .map(|g| g.return_type.as_str())
            .unwrap_or("?");
        let get = if self.getter.is_some() { " get;" } else { "" };
        let set = if self.setter.is_some() { " set;" } else { "" };
        write!(f, "{ty} {} {{{get}{set} }}", self.name)
    }
}

fn snapshot_type(game: &Arc<Game>, view: TypeView<'_>) -> Il2CppTypeView {
    Il2CppTypeView {
        game: Arc::clone(game),
        index: view.index(),
    }
}

fn snapshot_field(view: FieldView<'_>) -> Il2CppFieldInfo {
    Il2CppFieldInfo {
        name: view.name().to_owned(),
        type_name: view.type_name(),
        is_static: view.is_static(),
        special_name: view.special_name().map(|n| n.as_str().to_string()),
        constant: view.constant(),
    }
}

fn snapshot_property(view: PropertyView<'_>) -> Il2CppPropertyInfo {
    Il2CppPropertyInfo {
        name: view.name().to_owned(),
        getter: view.getter().map(snapshot_method),
        setter: view.setter().map(snapshot_method),
    }
}

fn snapshot_method(view: MethodView<'_>) -> Il2CppMethodInfo {
    Il2CppMethodInfo {
        name: view.name().to_owned(),
        return_type: view.return_type_name(),
        parameters: view
            .parameters()
            .map(|p| (p.type_name(), p.name().to_owned()))
            .collect(),
        is_static: view.is_static(),
        code_address: view.code_address(),
    }
}

// ---------------------------------------------------------------------------
// Registration
// ---------------------------------------------------------------------------

pub(super) fn register(registry: &Registry, dotnet: &mut ModuleBuilder<'_>) {
    let mut il2cpp = dotnet.submodule("il2cpp");

    // --- open ---

    il2cpp.named_function(
        "open",
        &["path"],
        |path: XurStr| -> Result<Il2CppGame, String> {
            Game::open(&*path)
                .map(|game| Il2CppGame(Arc::new(game)))
                .map_err(error_text)
        },
    );

    il2cpp.named_function(
        "from_files",
        &["metadata", "binary"],
        |metadata: XurStr, binary: XurStr| -> Result<Il2CppGame, String> {
            Game::from_files(&*metadata, &*binary)
                .map(|game| Il2CppGame(Arc::new(game)))
                .map_err(error_text)
        },
    );

    il2cpp.named_function(
        "from_bytes",
        &["metadata", "binary"],
        |metadata: Vec<u8>, binary: Vec<u8>| -> Result<Il2CppGame, String> {
            Game::from_bytes(metadata, &binary)
                .map(|game| Il2CppGame(Arc::new(game)))
                .map_err(error_text)
        },
    );

    // --- Game methods ---

    il2cpp
        .ty_named::<Il2CppGame>("Game")
        .method("types", |g: &Il2CppGame| -> Vec<Il2CppTypeView> {
            g.0.types().map(|tv| snapshot_type(&g.0, tv)).collect()
        })
        .named_method(
            "find_type",
            &["name"],
            |g: &Il2CppGame, name: String| -> Option<Il2CppTypeView> {
                g.0.find_type(&name).map(|tv| snapshot_type(&g.0, tv))
            },
        )
        .method("image_names", |g: &Il2CppGame| -> Vec<String> {
            g.0.image_names().map(|s| s.to_owned()).collect()
        })
        // The declaration assemblies in memory, as (file name, module): no
        // filesystem needed (the browser saves them with module.write()).
        .method(
            "generate",
            |g: &Il2CppGame| -> Result<Vec<(String, super::DotnetModule)>, String> {
                Ok(g.0
                    .generate()
                    .map_err(error_text)?
                    .into_iter()
                    .map(|a| {
                        let module =
                            super::DotnetModule::from_shared(Arc::new(Mutex::new(a.module)));
                        (a.file_name, module)
                    })
                    .collect())
            },
        )
        .named_method(
            "write_assemblies",
            &["dir"],
            |g: &Il2CppGame, dir: XurStr| -> Result<Vec<String>, String> {
                g.0.write_assemblies(&*dir)
                    .map(|paths| paths.into_iter().map(|p| p.display().to_string()).collect())
                    .map_err(error_text)
            },
        )
        .named_method(
            "bytes_at",
            &["vaddr", "len"],
            |g: &Il2CppGame, vaddr: u64, len: usize| -> Option<Vec<u8>> {
                g.0.bytes_at(vaddr, len)
            },
        );

    // --- TypeView methods ---

    il2cpp
        .ty_named::<Il2CppTypeView>("TypeView")
        .method("name", |tv: &Il2CppTypeView| -> String {
            let types: Vec<_> = tv.game.types().collect();
            types
                .iter()
                .find(|t| t.index() == tv.index)
                .map(|t| t.name().to_owned())
                .unwrap_or_default()
        })
        .method("namespace", |tv: &Il2CppTypeView| -> String {
            let types: Vec<_> = tv.game.types().collect();
            types
                .iter()
                .find(|t| t.index() == tv.index)
                .map(|t| t.namespace().to_owned())
                .unwrap_or_default()
        })
        .method("full_name", |tv: &Il2CppTypeView| -> String {
            let types: Vec<_> = tv.game.types().collect();
            types
                .iter()
                .find(|t| t.index() == tv.index)
                .map(|t| t.full_name())
                .unwrap_or_default()
        })
        .method("image_name", |tv: &Il2CppTypeView| -> String {
            let types: Vec<_> = tv.game.types().collect();
            types
                .iter()
                .find(|t| t.index() == tv.index)
                .map(|t| t.image_name().to_owned())
                .unwrap_or_default()
        })
        .method("flags", |tv: &Il2CppTypeView| -> i64 {
            let types: Vec<_> = tv.game.types().collect();
            types
                .iter()
                .find(|t| t.index() == tv.index)
                .map(|t| t.flags() as i64)
                .unwrap_or(0)
        })
        .method("base_type_name", |tv: &Il2CppTypeView| -> Option<String> {
            let types: Vec<_> = tv.game.types().collect();
            types
                .iter()
                .find(|t| t.index() == tv.index)
                .and_then(|t| t.base_type_name())
        })
        .method("enum_values", |tv: &Il2CppTypeView| -> Vec<(String, i64)> {
            let types: Vec<_> = tv.game.types().collect();
            types
                .iter()
                .find(|t| t.index() == tv.index)
                .map(|t| {
                    t.enum_values()
                        .into_iter()
                        .map(|(name, value)| (name.to_owned(), value))
                        .collect()
                })
                .unwrap_or_default()
        })
        .method(
            "declaring_type",
            |tv: &Il2CppTypeView| -> Option<Il2CppTypeView> {
                let types: Vec<_> = tv.game.types().collect();
                types
                    .iter()
                    .find(|t| t.index() == tv.index)
                    .and_then(|t| t.declaring_type())
                    .map(|dt| snapshot_type(&tv.game, dt))
            },
        )
        .method(
            "nested_types",
            |tv: &Il2CppTypeView| -> Vec<Il2CppTypeView> {
                let types: Vec<_> = tv.game.types().collect();
                match types.iter().find(|t| t.index() == tv.index) {
                    Some(t) => t
                        .nested_types()
                        .map(|nt| snapshot_type(&tv.game, nt))
                        .collect(),
                    None => Vec::new(),
                }
            },
        )
        .named_method(
            "find_field",
            &["name"],
            |tv: &Il2CppTypeView, name: String| -> Option<Il2CppFieldInfo> {
                let types: Vec<_> = tv.game.types().collect();
                types
                    .iter()
                    .find(|t| t.index() == tv.index)
                    .and_then(|t| t.find_field(&name))
                    .map(snapshot_field)
            },
        )
        .named_method(
            "find_method",
            &["name"],
            |tv: &Il2CppTypeView, name: String| -> Option<Il2CppMethodInfo> {
                let types: Vec<_> = tv.game.types().collect();
                types
                    .iter()
                    .find(|t| t.index() == tv.index)
                    .and_then(|t| t.find_method(&name))
                    .map(snapshot_method)
            },
        )
        .method("fields", |tv: &Il2CppTypeView| -> Vec<Il2CppFieldInfo> {
            let types: Vec<_> = tv.game.types().collect();
            match types.iter().find(|t| t.index() == tv.index) {
                Some(view) => view.fields().map(snapshot_field).collect(),
                None => Vec::new(),
            }
        })
        .method("methods", |tv: &Il2CppTypeView| -> Vec<Il2CppMethodInfo> {
            let types: Vec<_> = tv.game.types().collect();
            match types.iter().find(|t| t.index() == tv.index) {
                Some(view) => view.methods().map(snapshot_method).collect(),
                None => Vec::new(),
            }
        })
        // The properties the type declares, each with its getter and setter.
        .method(
            "properties",
            |tv: &Il2CppTypeView| -> Vec<Il2CppPropertyInfo> {
                let types: Vec<_> = tv.game.types().collect();
                match types.iter().find(|t| t.index() == tv.index) {
                    Some(view) => view.properties().map(snapshot_property).collect(),
                    None => Vec::new(),
                }
            },
        )
        // The interfaces the type implements directly, as C#-like names
        // (`IEnumerable<int>`); inherited ones aren't listed.
        .method("interface_names", |tv: &Il2CppTypeView| -> Vec<String> {
            let types: Vec<_> = tv.game.types().collect();
            types
                .iter()
                .find(|t| t.index() == tv.index)
                .map(|t| t.interface_names())
                .unwrap_or_default()
        });

    // --- FieldView / MethodView read-only accessors ---

    il2cpp
        .ty_named::<Il2CppFieldInfo>("FieldView")
        .method("name", |f: &Il2CppFieldInfo| f.name.clone())
        .method("type_name", |f: &Il2CppFieldInfo| f.type_name.clone())
        .method("is_static", |f: &Il2CppFieldInfo| f.is_static)
        // `"value__"` for an enum's underlying-value backing field, else `none`.
        .method("special_name", |f: &Il2CppFieldInfo| -> Option<String> {
            f.special_name.clone()
        })
        .method("constant", |f: &Il2CppFieldInfo| -> Option<ConstantValue> {
            f.constant.clone()
        });

    il2cpp
        .ty_named::<Il2CppMethodInfo>("MethodView")
        .method("name", |m: &Il2CppMethodInfo| m.name.clone())
        .method("return_type", |m: &Il2CppMethodInfo| m.return_type.clone())
        .method("is_static", |m: &Il2CppMethodInfo| m.is_static)
        .method("parameter_names", |m: &Il2CppMethodInfo| -> Vec<String> {
            m.parameters.iter().map(|(_, n)| n.clone()).collect()
        })
        .method(
            "parameter_type_names",
            |m: &Il2CppMethodInfo| -> Vec<String> {
                m.parameters.iter().map(|(t, _)| t.clone()).collect()
            },
        )
        .method("code_address", |m: &Il2CppMethodInfo| -> Option<i64> {
            m.code_address.map(|a| a as i64)
        });

    il2cpp
        .ty_named::<Il2CppPropertyInfo>("PropertyView")
        .method("name", |p: &Il2CppPropertyInfo| p.name.clone())
        .method(
            "getter",
            |p: &Il2CppPropertyInfo| -> Option<Il2CppMethodInfo> { p.getter.clone() },
        )
        .method(
            "setter",
            |p: &Il2CppPropertyInfo| -> Option<Il2CppMethodInfo> { p.setter.clone() },
        );

    // Walk the remaining reflected shapes (Binary, Metadata, GeneratedAssembly
    // and their reachable structs/enums).
    let skip = [
        <Game as Facet>::SHAPE,
        <TypeView as Facet>::SHAPE,
        <FieldView as Facet>::SHAPE,
        <MethodView as Facet>::SHAPE,
        <ParameterView as Facet>::SHAPE,
        <PropertyView as Facet>::SHAPE,
    ];
    crate::reflect::walk::register(
        registry,
        &mut il2cpp,
        hao_il2cpp::reflect::roots(),
        submodule_of,
        &skip,
    );
}

fn submodule_of(shape: &facet::Shape) -> Option<&'static str> {
    let path = shape.module_path?;
    if !path.starts_with("hao_il2cpp") {
        return None;
    }
    let mut segments = path.split("::");
    let _ = segments.next(); // "hao_il2cpp"
    match segments.next() {
        Some("binary") => Some("binary"),
        Some("metadata") => Some("metadata"),
        Some("generate") => Some("generate"),
        Some("game") => Some(""),
        _ => Some(""),
    }
}
