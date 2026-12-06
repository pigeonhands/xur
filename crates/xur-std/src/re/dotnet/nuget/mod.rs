//! `std::re::dotnet::nuget`: assemblies from NuGet, into memory. An assembly
//! is found the way a reference names it (`System.Runtime`, `9.0.0.0`), in
//! the packages .NET ships it in; a package's zip is read with ranged
//! requests, so only the one DLL is downloaded. Nothing is written to a file
//! or cached: the bytes go to `dotnet::parse`, or `nuget::resolve` hands them
//! to `Module.load_dependencies`.
//!
//! ```text
//! use std::re::dotnet::{self, nuget};
//! let m = dotnet::parse(nuget::fetch("System.Runtime", "9.0.0.0")?)?;
//! let imp = dotnet::parse(nuget::fetch("System.Runtime", "9.0.0.0", nuget::options().implementation())?)?;
//! let json = dotnet::parse(nuget::package("Newtonsoft.Json")?.dll("Newtonsoft.Json")?)?;
//! app.load_dependencies(nuget::resolve);   // each reference, from NuGet
//! ```
//!
//! Requests go through `std::http`'s transport (ureq natively, the
//! browser's elsewhere, which needs the feed to allow cross-origin reads, as
//! nuget.org does).

mod feed;
mod rules;

use std::sync::{Arc, Mutex};

use facet::Facet;
use xur_runtime::registry::ModuleBuilder;
use xur_runtime::{OptionalArg, Registry, XurStr};

pub use feed::{NUGET_ORG, ZipEntry};
pub use rules::{Candidate, Kind, Options, candidates, classify, find, tfm_rank};

use super::DotnetModule;
use super::resolve::AssemblyLoadResult;

/// A downloaded assembly and where it came from.
#[derive(Facet, Clone)]
#[facet(opaque)]
pub struct Assembly {
    pub data: Arc<Vec<u8>>,
    pub package: String,
    /// The package's version.
    pub version: String,
    /// Its name inside the package (`ref/net9.0/System.Runtime.dll`).
    pub entry: String,
    pub kind: Kind,
}

impl std::fmt::Display for Assembly {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "Assembly({} {} {})",
            self.package, self.version, self.entry
        )
    }
}

/// A package on a feed, its zip listing read (nothing downloaded yet).
#[derive(Facet, Clone)]
#[facet(opaque)]
pub struct Package {
    feed: String,
    id: String,
    version: String,
    entries: Arc<Vec<ZipEntry>>,
}

impl std::fmt::Display for Package {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Package({} {})", self.id, self.version)
    }
}

/// One file inside a package's zip.
#[derive(Facet, Clone)]
#[facet(opaque)]
pub struct Entry {
    url: String,
    entry: ZipEntry,
}

impl std::fmt::Display for Entry {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Entry({})", self.entry.name)
    }
}

impl Entry {
    fn read(&self) -> Result<Vec<u8>, String> {
        feed::extract(&self.url, &self.entry)
    }
}

/// Options for a lookup: built with `nuget::options()` and its methods.
#[derive(Facet, Clone, Default)]
#[facet(opaque)]
pub struct Fetch(Arc<Mutex<Options>>);

impl std::fmt::Display for Fetch {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Fetch({:?})", self.get())
    }
}

impl Fetch {
    fn get(&self) -> Options {
        self.0.lock().unwrap().clone()
    }

    /// A copy with `change` made.
    fn with(&self, change: impl FnOnce(&mut Options)) -> Fetch {
        let mut options = self.get();
        change(&mut options);
        Fetch(Arc::new(Mutex::new(options)))
    }
}

fn options_of(options: OptionalArg<Fetch>) -> Options {
    options.0.map(|f| f.get()).unwrap_or_default()
}

/// `name`'s file name: `System.Runtime` → `System.Runtime.dll`.
fn dll_file(name: &str) -> String {
    let lower = name.to_lowercase();
    if lower.ends_with(".dll") || lower.ends_with(".exe") || lower.ends_with(".winmd") {
        name.to_string()
    } else {
        format!("{name}.dll")
    }
}

/// The folders a package's DLL is looked for in, `kind`'s first.
fn package_folders(options: &Options) -> Vec<String> {
    let reference = ["ref/".to_string(), "build/".to_string()];
    let implementation = ["lib/".to_string(), format!("runtimes/{}/lib/", options.rid)];
    match options.kind {
        Kind::Implementation => implementation.into_iter().chain(reference).collect(),
        _ => reference.into_iter().chain(implementation).collect(),
    }
}

/// Assembly `name` (`version` as a reference names it, or empty for the
/// newest) from the first candidate package that has it.
pub fn fetch_assembly(name: &str, version: &str, options: &Options) -> Result<Assembly, String> {
    let file = dll_file(name);
    for candidate in candidates(name, version, options) {
        let list = feed::versions(&options.feed, &candidate.package)?;
        let chosen = match &options.package_version {
            Some(v) => Some(v.clone()),
            None => feed::pick(&list, candidate.major, options.prerelease),
        };
        let Some(chosen) = chosen else { continue };
        let major = chosen.split('.').next().unwrap_or("0");
        let folders: Vec<String> = candidate
            .folders
            .iter()
            .map(|f| f.replace("{major}", major))
            .collect();
        let url = feed::nupkg(&options.feed, &candidate.package, &chosen);
        let listing = feed::directory(&url)?;
        let Some(entry) = find(&listing, &file, &folders, options.tfm.as_deref()) else {
            continue;
        };
        let data = feed::extract(&url, entry)?;
        return Ok(Assembly {
            data: Arc::new(data),
            package: candidate.package,
            version: chosen,
            entry: entry.name.clone(),
            kind: classify(&entry.name).0,
        });
    }
    Err(format!(
        "NuGet has no {:?} assembly {name}{}",
        options.kind,
        if version.is_empty() {
            String::new()
        } else {
            format!(" {version}")
        }
    ))
}

/// Package `id` (`version`, else the newest) with its zip listing read.
pub fn open_package(id: &str, version: Option<&str>, options: &Options) -> Result<Package, String> {
    let version = match version {
        Some(v) => v.to_string(),
        None => {
            let list = feed::versions(&options.feed, id)?;
            if list.is_empty() {
                return Err(format!("NuGet has no package {id}"));
            }
            feed::pick(&list, None, options.prerelease)
                .ok_or_else(|| format!("{id} has no stable version (allow prereleases)"))?
        }
    };
    let url = feed::nupkg(&options.feed, id, &version);
    Ok(Package {
        feed: options.feed.clone(),
        id: id.to_string(),
        entries: Arc::new(feed::directory(&url)?),
        version,
    })
}

impl Package {
    fn url(&self) -> String {
        feed::nupkg(&self.feed, &self.id, &self.version)
    }

    fn entry(&self, entry: &ZipEntry) -> Entry {
        Entry {
            url: self.url(),
            entry: entry.clone(),
        }
    }

    fn find(&self, name: &str, options: &Options) -> Option<Entry> {
        find(
            &self.entries,
            &dll_file(name),
            &package_folders(options),
            options.tfm.as_deref(),
        )
        .map(|e| self.entry(e))
    }
}

/// What `nuget::resolve` gives `load_dependencies` for `name`: the module
/// from NuGet, or `Ignore` when NuGet doesn't have it.
fn resolve(name: &str, options: &Options) -> AssemblyLoadResult {
    match fetch_assembly(name, "", options)
        .and_then(|a| hao::Module::from_bytes(&a.data).map_err(crate::error_text))
    {
        Ok(module) => AssemblyLoadResult::Loaded(DotnetModule(Arc::new(Mutex::new(module)))),
        Err(_) => AssemblyLoadResult::Ignore,
    }
}

pub(super) fn register(registry: &Registry, dotnet: &mut ModuleBuilder<'_>) {
    let mut nuget = dotnet.submodule("nuget");

    nuget
        .function("options", Fetch::default)
        .named_function(
            "versions",
            &["package", "prerelease"],
            |id: XurStr, prerelease: OptionalArg<bool>| -> Result<Vec<String>, String> {
                let mut list = feed::versions(NUGET_ORG, &id)?;
                if !prerelease.0.unwrap_or(false) {
                    list.retain(|v| !v.contains('-'));
                }
                list.sort_by(|a, b| feed::compare_versions(b, a));
                Ok(list)
            },
        )
        .named_function(
            "package",
            &["id", "version", "options"],
            |id: XurStr, version: OptionalArg<XurStr>, options: OptionalArg<Fetch>| {
                open_package(&id, version.0.as_deref(), &options_of(options))
            },
        )
        .named_function(
            "fetch",
            &["name", "version", "options"],
            |name: XurStr,
             version: XurStr,
             options: OptionalArg<Fetch>|
             -> Result<Vec<u8>, String> {
                fetch_assembly(&name, &version, &options_of(options)).map(|a| a.data.to_vec())
            },
        )
        .named_function(
            "fetch_assembly",
            &["name", "version", "options"],
            |name: XurStr, version: XurStr, options: OptionalArg<Fetch>| {
                fetch_assembly(&name, &version, &options_of(options))
            },
        )
        .named_function(
            "candidates",
            &["name", "version", "options"],
            |name: XurStr, version: XurStr, options: OptionalArg<Fetch>| -> Vec<Candidate> {
                candidates(&name, &version, &options_of(options))
            },
        )
        .named_function("resolve", &["name"], |name: XurStr| {
            resolve(&name, &Options::default())
        })
        .named_function(
            "resolve_with",
            &["name", "options"],
            |name: XurStr, options: Fetch| resolve(&name, &options.get()),
        );

    nuget
        .ty::<Fetch>("Fetch")
        .method("reference", |f: &Fetch| {
            f.with(|o| o.kind = Kind::Reference)
        })
        .method("implementation", |f: &Fetch| {
            f.with(|o| o.kind = Kind::Implementation)
        })
        .named_method("kind", &["kind"], |f: &Fetch, kind: Kind| {
            f.with(|o| o.kind = kind)
        })
        .named_method("tfm", &["tfm"], |f: &Fetch, tfm: XurStr| {
            f.with(|o| o.tfm = Some(tfm.to_string()))
        })
        .named_method("rid", &["rid"], |f: &Fetch, rid: XurStr| {
            f.with(|o| o.rid = rid.to_string())
        })
        .named_method("prerelease", &["allow"], |f: &Fetch, allow: bool| {
            f.with(|o| o.prerelease = allow)
        })
        .named_method("package", &["id"], |f: &Fetch, id: XurStr| {
            f.with(|o| o.package = Some(id.to_string()))
        })
        .named_method("package_version", &["version"], |f: &Fetch, v: XurStr| {
            f.with(|o| o.package_version = Some(v.to_string()))
        })
        .named_method("feed", &["url"], |f: &Fetch, url: XurStr| {
            f.with(|o| o.feed = url.to_string())
        });

    nuget
        .ty::<Package>("Package")
        .method("id", |p: &Package| p.id.clone())
        .method("version", |p: &Package| p.version.clone())
        .method("entries", |p: &Package| -> Vec<Entry> {
            p.entries.iter().map(|e| p.entry(e)).collect()
        })
        .method("dlls", |p: &Package| -> Vec<Entry> {
            p.entries
                .iter()
                .filter(|e| e.name.to_lowercase().ends_with(".dll"))
                .map(|e| p.entry(e))
                .collect()
        })
        .named_method(
            "find",
            &["name", "options"],
            |p: &Package, name: XurStr, options: OptionalArg<Fetch>| -> Option<Entry> {
                p.find(&name, &options_of(options))
            },
        )
        .named_method(
            "dll",
            &["name", "options"],
            |p: &Package, name: XurStr, options: OptionalArg<Fetch>| -> Result<Vec<u8>, String> {
                p.find(&name, &options_of(options))
                    .ok_or_else(|| format!("{} {} has no {}", p.id, p.version, dll_file(&name)))?
                    .read()
            },
        );

    nuget
        .ty::<Entry>("Entry")
        .method("name", |e: &Entry| e.entry.name.clone())
        .method("size", |e: &Entry| e.entry.size as i64)
        .method("kind", |e: &Entry| classify(&e.entry.name).0)
        .method("tfm", |e: &Entry| classify(&e.entry.name).1)
        .method("rid", |e: &Entry| classify(&e.entry.name).2)
        .method("read", |e: &Entry| -> Result<Vec<u8>, String> { e.read() });

    nuget
        .ty::<Assembly>("Assembly")
        .method("data", |a: &Assembly| -> Vec<u8> { a.data.to_vec() })
        .method("package", |a: &Assembly| a.package.clone())
        .method("version", |a: &Assembly| a.version.clone())
        .method("entry", |a: &Assembly| a.entry.clone())
        .method("kind", |a: &Assembly| a.kind);

    crate::re::walk::register(
        registry,
        &mut nuget,
        &[<Kind as Facet>::SHAPE, <Candidate as Facet>::SHAPE],
        |shape| {
            shape
                .module_path
                .is_some_and(|p| p.contains("::dotnet::nuget"))
                .then_some("")
        },
        &[],
    );
}
