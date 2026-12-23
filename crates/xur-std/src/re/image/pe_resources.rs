//! A PE file's resources as a tree: directories keyed by an id or a name,
//! down to the leaves that say where a resource's bytes are.

use pewter::PEFile;
use pewter::pe::sections::rsrc::{
    ResourceData, ResourceDataDirectory, ResourceDirectory, ResourceId, ResourceLeaf, ResourceNode,
    read_resource_tree, resource_type_name,
};
use xur_runtime::XurStr;
use xur_runtime::registry::ModuleBuilder;

use crate::error_text;

/// The standard resource types as `(name, id)`, the name without its `RT_`
/// prefix: every 16-bit id pewter has a name for.
fn resource_types() -> Vec<(&'static str, i64)> {
    (0..=u32::from(u16::MAX))
        .filter_map(|id| {
            let name = resource_type_name(id)?;
            Some((name.strip_prefix("RT_").unwrap_or(name), i64::from(id)))
        })
        .collect()
}

/// Methods of `pe::PEFile` and the functions of `std::re::pe` for resources.
pub(super) fn register(pe: &mut ModuleBuilder<'_>) {
    pe.ty_existing::<PEFile<'static>>()
        // The resource tree; `none` when the image has no resource
        // directory.
        .method("resource_tree", |f: &PEFile<'static>| {
            f.read_resource_tree().map_err(error_text)
        })
        // The bytes of the resource `data` (a leaf's `data`); `none` when
        // they are not all in the file.
        .named_method(
            "resource_data",
            &["data"],
            |f: &PEFile<'static>, data: ResourceData| f.resource_data(&data).map(<[u8]>::to_vec),
        );

    // The resource tree in the bytes at the resource data directory, which
    // every offset in the tree counts from.
    pe.named_function(
        "read_resource_tree",
        &["resource_directory_bytes"],
        |resource_directory_bytes: Vec<u8>| {
            read_resource_tree(&resource_directory_bytes).map_err(error_text)
        },
    )
    // The `RT_*` name of a standard resource type id.
    .named_function(
        "resource_type_name",
        &["resource_type_id"],
        |resource_type_id: u32| resource_type_name(resource_type_id),
    );

    // The ids of the first level of a resource tree.
    pe.repr_enum("ResourceType", &resource_types());
}

/// Methods of the types the shape walk registers.
pub(super) fn register_type_methods(pe: &mut ModuleBuilder<'_>) {
    pe.ty_existing::<ResourceDataDirectory>()
        // The bytes of the resource directory, and its RVA.
        .method("bytes", |directory: &ResourceDataDirectory| {
            directory.bytes().to_vec()
        })
        .method("virtual_address", |directory: &ResourceDataDirectory| {
            directory.virtual_address()
        })
        .method("tree", |directory: &ResourceDataDirectory| {
            directory.tree().map_err(error_text)
        })
        // The bytes of the resource `data`, when they lie inside the
        // resource directory, as they normally do.
        .named_method(
            "data",
            &["data"],
            |directory: &ResourceDataDirectory, data: ResourceData| {
                directory.data(&data).map(<[u8]>::to_vec)
            },
        );
    pe.ty_existing::<ResourceDirectory>()
        // What the entry keyed `id` leads to.
        .named_method(
            "find",
            &["id"],
            |directory: &ResourceDirectory, id: ResourceId| directory.find(&id).cloned(),
        )
        // What the entry with the numeric id `id` leads to.
        .named_method(
            "find_id",
            &["id"],
            |directory: &ResourceDirectory, id: u32| directory.find_id(id).cloned(),
        )
        // What the entry named exactly `name` leads to.
        .named_method(
            "find_name",
            &["name"],
            |directory: &ResourceDirectory, name: XurStr| directory.find_name(&name).cloned(),
        )
        // Every leaf under the directory with the keys that lead to it, in
        // file order.
        .method("leaves", |directory: &ResourceDirectory| directory.leaves());
    pe.ty_existing::<ResourceNode>()
        .method("as_directory", |node: &ResourceNode| {
            node.as_directory().cloned()
        })
        .method("as_data", |node: &ResourceNode| node.as_data().cloned());
    pe.ty_existing::<ResourceId>()
        .method("as_id", |id: &ResourceId| id.as_id())
        .method("as_name", |id: &ResourceId| id.as_name().map(str::to_owned))
        // The key as text: the number, or the name.
        .method("to_text", |id: &ResourceId| id.to_string());
    pe.ty_existing::<ResourceLeaf>()
        // The first key: the resource type (see `ResourceType`).
        .method("resource_type", |leaf: &ResourceLeaf| {
            leaf.resource_type().cloned()
        })
        // The second key: the resource's name or id.
        .method("name", |leaf: &ResourceLeaf| leaf.name().cloned())
        // The third key: the language id.
        .method("language", |leaf: &ResourceLeaf| leaf.language().cloned());
}
