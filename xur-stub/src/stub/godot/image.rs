//! Texture pixels: a script's textures are [`ManagedObject`]s, which
//! hao-godot reads back from the GPU.

use hao_godot::engine::{image, texture2d};
use hao_godot::{Texture2D, TextureRgba};
use hao_runtime::{Runtime, SharedObjectHandle};
use xur_runtime::registry::ModuleBuilder;

use super::scene::handle_of;
use crate::stub::coreclr::ManagedObject;

/// What a script gets for a texture: its width, its height and four bytes a
/// pixel.
type Pixels = (i64, i64, Vec<u8>);

/// The runtime and the handle of `texture`, which must not be null.
fn texture_handle(
    texture: &ManagedObject,
) -> Result<(&'static Runtime, SharedObjectHandle), String> {
    let runtime = hao_godot::runtime().map_err(|e| e.to_string())?;
    let handle = handle_of(runtime, texture);
    if handle.is_null() {
        return Err("null texture".into());
    }
    Ok((runtime, handle))
}

/// The pixels of `texture`, an `AtlasTexture`'s cut out of its atlas.
fn read(texture: &ManagedObject) -> Result<Pixels, String> {
    let (_, handle) = texture_handle(texture)?;
    // SAFETY: the script vouches the object is a texture.
    let texture = unsafe { Texture2D::from_handle(handle) };
    let TextureRgba {
        width,
        height,
        pixels,
    } = texture.read_rgba().map_err(|e| e.to_string())?;
    Ok((width.into(), height.into(), pixels))
}

/// The pixels of what `texture` has on the GPU: for an `AtlasTexture` its
/// whole atlas.
fn read_whole(texture: &ManagedObject) -> Result<Pixels, String> {
    let (runtime, handle) = texture_handle(texture)?;
    let get_rid = texture2d::GET_RID
        .resolve(runtime)
        .map_err(|e| e.to_string())?;
    // SAFETY: `Rid Resource.GetRid()`, a struct of one `ulong` that is
    // returned like the integer, on the texture.
    let rid =
        unsafe { runtime.call_on_handle(get_rid, &handle, &[]) }.map_err(|e| e.to_string())?;
    if rid == 0 {
        return Err("texture RID is 0".into());
    }
    let (width, height, pixels) =
        image::extract_rgba_compound(runtime, rid).map_err(|e| e.to_string())?;
    Ok((width.into(), height.into(), pixels))
}

pub(super) fn register(m: &mut ModuleBuilder<'_>) {
    m.named_function(
        "texture_to_rgba",
        &["tex"],
        |tex: ManagedObject| -> Result<Pixels, String> { read(&tex) },
    );

    m.named_function(
        "texture_to_rgba_direct",
        &["tex"],
        |tex: ManagedObject| -> Result<Pixels, String> { read_whole(&tex) },
    );

    // Done on the script's thread: inside a hook on compiled code a thread is
    // in cooperative mode, where the methods the readers call can't be looked
    // up.
    m.named_function("resolve_image_bindings", &[], || -> Result<(), String> {
        let runtime = hao_godot::runtime().map_err(|e| e.to_string())?;
        image::warm_texture_readback(runtime).map_err(|e| e.to_string())
    });
}
