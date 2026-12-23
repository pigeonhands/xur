//! The union arguments the `dotnet` functions take: a type name, an assembly
//! name or a well-known value, each given in any of several forms.

use std::borrow::Cow;

use hao::prelude::well_known::*;
use hao::prelude::*;
use xur_runtime::{Nested, XurStr, one_of};

use super::types::{DotnetTypeDef, DotnetTypeRef};

one_of! {
    /// A .NET type name argument, mirroring hao's `TypeName`: a `WellKnown`
    /// value (`dotnet::WellKnown::System(..)`) or any namespace's bare type
    /// (`dotnet::SystemType::Object`), a full `Namespace.Name` string, or a
    /// `(namespace, name)` pair.
    pub enum TypeNameArg as "TypeName" {
        // `Nested` takes a bare namespace type too, wrapped into its `WellKnown`
        // variant by reflection, so a namespace hao adds needs no change here.
        Known(Nested<WellKnown>),
        // A `(namespace, name)` pair. `String`, not `XurStr`: tuple marshalling
        // goes through facet, which `XurStr` does not implement.
        Parts((String, String)),
        Full(XurStr),
    }
}

// `TypeNameArg` is itself a hao `TypeName`, so every call site can pass it
// straight to `full_name_is` / `extends_type` without matching the variant.
impl TypeName for TypeNameArg {
    fn type_name(&self) -> (Cow<'_, str>, Cow<'_, str>) {
        match self {
            TypeNameArg::Known(wk) => {
                // Use the metadata name (arity suffix included, e.g. `HashSet`1`)
                // so this resolves a generic type's reference, not just `HashSet`.
                let (namespace, name) = wk.0.metadata_full_name();
                (Cow::Borrowed(namespace), Cow::Borrowed(name))
            }
            TypeNameArg::Full(s) => {
                let full: &str = &s.0;
                let (namespace, name) = full.rsplit_once('.').unwrap_or(("", full));
                (Cow::Borrowed(namespace), Cow::Borrowed(name))
            }
            TypeNameArg::Parts((namespace, name)) => {
                (Cow::Borrowed(namespace), Cow::Borrowed(name))
            }
        }
    }
}

impl TypeNameArg {
    /// The `(namespace, name)` parts as owned strings.
    pub(super) fn parts(&self) -> (String, String) {
        let (ns, name) = self.type_name();
        (ns.into_owned(), name.into_owned())
    }

    /// The full `Namespace.Name` string.
    pub(super) fn full_name(&self) -> String {
        let (ns, name) = self.type_name();
        if ns.is_empty() {
            name.into_owned()
        } else {
            format!("{ns}.{name}")
        }
    }
}

one_of! {
    /// An assembly-reference argument, mirroring hao's `AssemblyName`: a
    /// [`WellKnownModule`] (`dotnet::WellKnownModule::SystemConsole`, carrying the
    /// stable public-key token), a plain assembly name string, or either of those
    /// paired with a `(major, minor, build, revision)` version.
    pub enum AssemblyNameArg as "AssemblyName" {
        // Bare forms first so a lone enum / string doesn't match the tuple forms.
        Known(WellKnownModule),
        Name(XurStr),
        KnownVersioned((WellKnownModule, (u16, u16, u16, u16))),
        NameVersioned((String, (u16, u16, u16, u16))),
    }
}

fn version_of(parts: (u16, u16, u16, u16)) -> Version {
    Version {
        major: parts.0,
        minor: parts.1,
        build: parts.2,
        revision: parts.3,
    }
}

// `AssemblyNameArg` is itself a hao `AssemblyName`, so it flows straight into
// `add_assembly_ref` without matching the variant at the call site.
impl AssemblyName for AssemblyNameArg {
    fn assembly_ref(&self) -> AssemblyRef {
        match self {
            AssemblyNameArg::Known(wk) => wk.assembly_ref(),
            AssemblyNameArg::Name(s) => {
                let name: &str = &s.0;
                name.assembly_ref()
            }
            AssemblyNameArg::KnownVersioned((wk, v)) => (*wk, version_of(*v)).assembly_ref(),
            AssemblyNameArg::NameVersioned((s, v)) => {
                let name: &str = s;
                (name, version_of(*v)).assembly_ref()
            }
        }
    }
}

one_of! {
    /// Any reflected well-known value whose serialize string `dotnet::name`
    /// reads: a `WellKnownModule`, or a `WellKnown` type (or any namespace's
    /// bare type).
    pub enum WellKnownAny {
        Module(WellKnownModule),
        Type(Nested<WellKnown>),
    }
}

/// A well-known BCL method argument: a full `WellKnownMethod`
/// (`WellKnownMethod::Console(ConsoleMethod::WriteLineStr)`) or any type's bare
/// method enum (`ConsoleMethod::WriteLineStr`), wrapped into its `WellKnownMethod`
/// variant by reflection, so every group in hao's catalog is accepted as it is
/// added, with no list to keep in sync. Shown as `AnyWellKnownMethod`.
pub(crate) type AnyWellKnownMethod = Nested<WellKnownMethod>;

one_of! {
    /// A type, in either form a script holds one: a module's own type
    /// definition (`TypeDefEntry`), or a reference to a type (`BaseTypeRef`,
    /// from `corlib_type`, `import_type`, `base_type()`, ...).
    pub enum TypeArg as "AnyType" {
        Def(DotnetTypeDef),
        Ref(DotnetTypeRef),
    }
}

impl TypeArg {
    /// The type as hao names one where a definition or a reference will do.
    pub(super) fn into_type(self) -> TypeDefOrRef {
        match self {
            TypeArg::Def(definition) => TypeDefOrRef::TypeDef(definition.0),
            TypeArg::Ref(reference) => reference.0,
        }
    }
}
