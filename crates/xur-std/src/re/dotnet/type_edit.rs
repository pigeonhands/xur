//! Copying, pruning and access checks over a module's types, and building
//! properties and events.
//!
//! ```text
//! let copy = ty.deep_clone();                     // own members, not shared
//! for base in ty.base_types() { io::println("{}", base.ty.full_name()); }
//! if !method.is_accessible_from(caller_type) { ... }
//! let used = module.referenced_types(ty);
//! module.retain_types(|ty| ty.is_visible());      // drop the rest
//! ty.add_property(dotnet::property("Count", sig::int32(), getter));
//! ```
//!
//! These add methods to types `mod.rs` registers (`Module`, `TypeDefEntry`,
//! `MethodEntry`, `FieldEntry`, `MemberToken`), through `ty_existing`, so it
//! runs after them.

use std::collections::HashSet;

use facet::Facet;
use hao::dotnet::entries::{Event, Property};
use hao::dotnet::signature::PropertySig;
use hao::prelude::*;
use xur_runtime::registry::ModuleBuilder;
use xur_runtime::{OptionalArg, Raise, RunResult, XurFn, XurStr, lock};

use super::types::{
    DotnetEvent, DotnetField, DotnetMethodEntry, DotnetModule, DotnetProperty, DotnetToken,
    DotnetTypeDef, DotnetTypeRef, DotnetTypeSig,
};

/// The declared accessibility of a method or field.
#[derive(Facet, Clone, Copy, PartialEq, Eq, Debug)]
#[repr(u8)]
pub enum MemberAccessibility {
    /// Not referenceable by name; reached only through its definition token.
    CompilerControlled,
    /// `private`: the declaring type and the types nested in it.
    Private,
    /// `private protected`: derived types of this assembly.
    FamilyAndAssembly,
    /// `internal`: this assembly.
    Assembly,
    /// `protected`: derived types.
    Family,
    /// `protected internal`: derived types, and this assembly.
    FamilyOrAssembly,
    /// `public`.
    Public,
}

impl From<hao::dotnet::entries::MemberAccessibility> for MemberAccessibility {
    fn from(accessibility: hao::dotnet::entries::MemberAccessibility) -> Self {
        use hao::dotnet::entries::MemberAccessibility as Declared;
        match accessibility {
            Declared::CompilerControlled => MemberAccessibility::CompilerControlled,
            Declared::Private => MemberAccessibility::Private,
            Declared::FamilyAndAssembly => MemberAccessibility::FamilyAndAssembly,
            Declared::Assembly => MemberAccessibility::Assembly,
            Declared::Family => MemberAccessibility::Family,
            Declared::FamilyOrAssembly => MemberAccessibility::FamilyOrAssembly,
            Declared::Public => MemberAccessibility::Public,
        }
    }
}

/// One base type of a type, from `TypeDefEntry.base_types`.
#[derive(Facet, Clone)]
pub struct BaseType {
    /// The base type's definition.
    pub ty: DotnetTypeDef,
    /// The type arguments it is instantiated with (`int` of `Base<int>`),
    /// in terms of the starting type's own generic parameters.
    pub type_args: Vec<DotnetTypeSig>,
}

/// The `keep` callback of `Module.retain_types`.
type KeepType = XurFn<fn(DotnetTypeDef) -> bool>;

/// `Module.retain_types`: asks `keep` about every top-level type with the
/// module unlocked (so `keep` may use the module), then removes the types it
/// turned down. A type added while `keep` ran is kept.
#[allow(clippy::mutable_key_type)] // `Entry` keys hash/compare by pointer identity.
fn retain_types(module: &DotnetModule, keep: &KeepType) -> RunResult<i64> {
    let types = lock(&module.0).types.clone();
    let mut removed: HashSet<Entry<TypeDef>> = HashSet::new();
    for ty in types {
        if !keep.call(DotnetTypeDef(ty.clone()))? {
            removed.insert(ty);
        }
    }
    Ok(lock(&module.0).retain_types(|ty| !removed.contains(ty)) as i64)
}

pub(super) fn register(dotnet: &mut ModuleBuilder<'_>) {
    dotnet.ty::<MemberAccessibility>();
    dotnet.ty::<BaseType>();

    // A property `name` of type `ty` with the given accessors, to add with
    // `TypeDefEntry.add_property`. It is an instance property when its
    // accessor is an instance method. The accessors are methods already
    // added to the type.
    dotnet.named_function(
        "property",
        &["name", "ty", "getter", "setter"],
        |name: XurStr,
         ty: DotnetTypeSig,
         getter: OptionalArg<DotnetMethodEntry>,
         setter: OptionalArg<DotnetMethodEntry>|
         -> DotnetProperty {
            let accessor = getter.0.as_ref().or(setter.0.as_ref());
            let signature = PropertySig {
                has_this: accessor.is_some_and(|method| method.0.get().signature.has_this()),
                ty: ty.0,
                params: Vec::new(),
            };
            let mut property = Property::new(PropertyFlags::empty(), &*name, signature);
            property.getter = getter.0.map(|method| method.0);
            property.setter = setter.0.map(|method| method.0);
            DotnetProperty(Entry::new(property))
        },
    );
    // An event `name` whose handlers are `event_type` delegates, with its
    // `add` and `remove` accessors, to add with `TypeDefEntry.add_event`.
    dotnet.named_function(
        "event",
        &["name", "event_type", "add", "remove"],
        |name: XurStr,
         event_type: DotnetTypeRef,
         add: OptionalArg<DotnetMethodEntry>,
         remove: OptionalArg<DotnetMethodEntry>|
         -> DotnetEvent {
            let mut event = Event::new(EventFlags::empty(), &*name, event_type.0);
            event.add = add.0.map(|method| method.0);
            event.remove = remove.0.map(|method| method.0);
            DotnetEvent(Entry::new(event))
        },
    );

    dotnet
        .ty_existing::<DotnetTypeDef>()
        // A copy of the type that shares nothing with it: its fields,
        // methods, properties, events and nested types are copied too. What
        // the copy refers to is unchanged: signatures and bodies still name
        // the original type's members where they did before.
        .method("deep_clone", |t: &DotnetTypeDef| -> DotnetTypeDef {
            let copy = t.0.get().deep_clone();
            DotnetTypeDef(Entry::new(copy))
        })
        // The type's base types, nearest first, each with the type arguments
        // it is instantiated with. Only bases whose definition is loaded are
        // walked: those of this module and of loaded dependencies.
        .method("base_types", |t: &DotnetTypeDef| -> Vec<BaseType> {
            t.0.base_types()
                .map(|(ty, type_args)| BaseType {
                    ty: DotnetTypeDef(ty),
                    type_args: type_args.into_iter().map(DotnetTypeSig).collect(),
                })
                .collect()
        })
        // Whether code in `referencing_type`, a type of the same assembly,
        // may name this type.
        .named_method(
            "is_accessible_from",
            &["referencing_type"],
            |t: &DotnetTypeDef, referencing_type: DotnetTypeDef| -> bool {
                t.0.is_accessible_from(&referencing_type.0)
            },
        )
        // Adds a property (from `dotnet::property`) and returns it.
        .named_method(
            "add_property",
            &["property"],
            |t: &DotnetTypeDef, property: DotnetProperty| -> DotnetProperty {
                t.0.get_mut().properties.push(property.0.clone());
                property
            },
        )
        // Adds an event (from `dotnet::event`) and returns it.
        .named_method(
            "add_event",
            &["event"],
            |t: &DotnetTypeDef, event: DotnetEvent| -> DotnetEvent {
                t.0.get_mut().events.push(event.0.clone());
                event
            },
        );

    dotnet
        .ty_existing::<DotnetMethodEntry>()
        .method(
            "accessibility",
            |m: &DotnetMethodEntry| -> MemberAccessibility { m.0.get().accessibility().into() },
        )
        // Whether code in `referencing_type`, a type of the same assembly,
        // may call or otherwise reference this method.
        .named_method(
            "is_accessible_from",
            &["referencing_type"],
            |m: &DotnetMethodEntry, referencing_type: DotnetTypeDef| -> bool {
                m.0.is_accessible_from(&referencing_type.0)
            },
        );

    dotnet
        .ty_existing::<DotnetField>()
        .method("accessibility", |f: &DotnetField| -> MemberAccessibility {
            f.0.get().accessibility().into()
        })
        .named_method(
            "is_accessible_from",
            &["referencing_type"],
            |f: &DotnetField, referencing_type: DotnetTypeDef| -> bool {
                f.0.is_accessible_from(&referencing_type.0)
            },
        );

    dotnet
        .ty_existing::<DotnetToken>()
        // Whether code in `referencing_type` may reference the method or
        // field this token names. A member of another assembly is taken as
        // accessible; a type token never is (it names no member).
        .named_method(
            "is_accessible_from",
            &["referencing_type"],
            |t: &DotnetToken, referencing_type: DotnetTypeDef| -> bool {
                t.0.is_accessible_from(&referencing_type.0)
            },
        );

    dotnet
        .ty_existing::<DotnetModule>()
        // The types of this module that `ty` refers to: in its base type and
        // interfaces, its members' signatures and bodies, and its attributes.
        .named_method(
            "referenced_types",
            &["ty"],
            |m: &DotnetModule, ty: DotnetTypeDef| -> Vec<DotnetTypeDef> {
                lock(&m.0)
                    .referenced_types(&ty.0)
                    .into_iter()
                    .map(DotnetTypeDef)
                    .collect()
            },
        )
        // Keeps the top-level types `keep` accepts and removes the others,
        // each with the types nested in it; returns how many top-level types
        // were removed. By value, so `keep` may use the module.
        .named_function(
            "retain_types",
            &["self", "keep"],
            |m: DotnetModule, keep: KeepType| -> Raise<i64> { Raise(retain_types(&m, &keep)) },
        );
}
