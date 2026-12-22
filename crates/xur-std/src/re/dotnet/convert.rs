//! How hao's flag sets and entries become xur values.

use facet::{Facet, Peek};
use hao::prelude::*;
use xur_runtime::convert::{reflect_error, to_value};
use xur_runtime::{Registry, Value};

// ---------------------------------------------------------------------------
// Converters: flags, entries, weak entries
// ---------------------------------------------------------------------------

macro_rules! flags_converter {
    ($registry:expr, $($ty:ty),* $(,)?) => {
        $(
            $registry.converter(<$ty as Facet>::SHAPE, |_, peek: Peek<'_, 'static>| {
                let flags: &$ty = peek.get().map_err(reflect_error)?;
                Ok(Value::int(flags.bits() as i64))
            });
        )*
    }
}

macro_rules! entry_converter {
    ($registry:expr, $($ty:ty),* $(,)?) => {
        $(
            $registry.converter(<Entry<$ty> as Facet>::SHAPE, |cx, peek: Peek<'_, 'static>| {
                let entry: &Entry<$ty> = peek.get().map_err(reflect_error)?;
                let guard = entry.get();
                to_value(cx, &*guard)
            });
        )*
    }
}

macro_rules! weak_entry_converter {
    ($registry:expr, $($ty:ty),* $(,)?) => {
        $(
            $registry.converter(<WeakEntry<$ty> as Facet>::SHAPE, |_, _peek: Peek<'_, 'static>| {
                Ok(Value::Unit)
            });
        )*
    }
}

pub(super) fn register_entries(registry: &Registry) {
    entry_converter!(
        registry,
        TypeDef,
        Method,
        Field,
        Property,
        Event,
        GenericParam,
        Param,
        Assembly,
        AssemblyRef,
        TypeRef,
        TypeSpec,
        MemberRef,
        MethodSpec,
        ModuleRef,
        ModuleDef,
        File,
        ExportedType,
        ManifestResource,
    );
    weak_entry_converter!(registry, TypeDef, Method, Field,);
}

pub(super) fn register_flags(registry: &Registry) {
    flags_converter!(
        registry,
        TypeAttributes,
        FieldFlags,
        MethodFlags,
        MethodImplFlags,
        ParamFlags,
        EventFlags,
        PropertyFlags,
        PInvokeMapFlags,
        AssemblyFlags,
        FileFlags,
        ManifestResourceFlags,
        GenericParamFlags,
        SignatureFlags,
    );
}
