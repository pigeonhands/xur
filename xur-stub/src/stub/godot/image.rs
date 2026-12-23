//! `godot::image` — extract pixel data from Godot textures.
//!
//! Card portrait textures are `AtlasTexture` subregions of a large
//! atlas.  `Texture2D.GetImage()` returns zero-filled data because
//! Godot doesn't keep CPU copies after GPU upload.  Instead we:
//!
//! 1. Detect `AtlasTexture` via `get_Atlas` / `get_Region`
//! 2. GPU-readback the atlas once via `RenderingServer.Texture2DGet`
//! 3. Cache the decompressed RGBA8 atlas by RID
//! 4. Crop to the per-card region in Rust
//!
//! All managed Image manipulation (Texture2DGet → Decompress → Convert →
//! GetData) happens inside a single `[UnmanagedCallersOnly]` compound
//! method so the thread stays in cooperative GC mode — managed object
//! pointers cannot be relocated between calls.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use xur_runtime::registry::ModuleBuilder;

use crate::stub::coreclr::ManagedObject;
use crate::stub::managed::object::ObjectValue;

/// An atlas read back from the GPU: RGBA8 rows, shared with every crop of it.
#[derive(Clone)]
struct CachedAtlas {
    width: u32,
    height: u32,
    data: Arc<[u8]>,
}

static ATLAS_CACHE: Mutex<Option<HashMap<u64, CachedAtlas>>> = Mutex::new(None);

/// Runs a binding call with the texture's address, the texture held in
/// place until the call returns.
fn with_address<T>(
    tex: &ManagedObject,
    call: impl FnOnce(usize) -> hao_runtime::Result<T>,
) -> Result<T, String> {
    crate::stub::managed::object::with_address(tex, |address| Ok(call(address)))
        .map_err(|e| e.to_string())?
        .map_err(|e| e.to_string())
}

fn readback_direct(
    rt: &hao_runtime::Runtime,
    tex: &ManagedObject,
) -> Result<(i64, i64, Vec<u8>), String> {
    let rid = with_address(tex, |texture| {
        hao_godot::engine::texture2d::get_rid(rt, texture)
    })?;
    if rid == 0 {
        return Err("texture RID is 0".into());
    }
    let (w, h, data) =
        hao_godot::engine::image::extract_rgba_compound(rt, rid).map_err(|e| e.to_string())?;
    Ok((w as i64, h as i64, data))
}

fn readback_atlas(
    rt: &hao_runtime::Runtime,
    tex: &ManagedObject,
) -> Result<(i64, i64, Vec<u8>), String> {
    let region = with_address(tex, |texture| {
        hao_godot::engine::atlas_texture::get_region(rt, texture)
    })?;
    let [rx, ry, rw, rh] = region;
    if rw <= 0.0 || rh <= 0.0 {
        return Err("not an atlas texture".into());
    }
    let rid = with_address(tex, |texture| {
        hao_godot::engine::texture2d::get_rid(rt, texture)
    })?;
    if rid == 0 {
        return Err("atlas RID is 0".into());
    }
    let atlas = get_or_readback_atlas(rt, rid)?;
    let region = Region::in_atlas(&atlas, rx, ry, rw, rh)?;
    let data = crop_rgba(&atlas, region);
    Ok((region.width as i64, region.height as i64, data))
}

fn get_or_readback_atlas(rt: &hao_runtime::Runtime, rid: u64) -> Result<CachedAtlas, String> {
    {
        let mut cache = ATLAS_CACHE.lock().unwrap_or_else(|e| e.into_inner());
        let map = cache.get_or_insert_with(HashMap::new);
        if let Some(atlas) = map.get(&rid) {
            return Ok(atlas.clone());
        }
    }

    let (width, height, data) =
        hao_godot::engine::image::extract_rgba_compound(rt, rid).map_err(|e| e.to_string())?;
    let atlas = CachedAtlas {
        width,
        height,
        data: data.into(),
    };

    let mut cache = ATLAS_CACHE.lock().unwrap_or_else(|e| e.into_inner());
    let map = cache.get_or_insert_with(HashMap::new);
    map.insert(rid, atlas.clone());
    Ok(atlas)
}

/// A rectangle of whole pixels that lies inside an atlas.
#[derive(Clone, Copy, Debug, PartialEq)]
struct Region {
    x: usize,
    y: usize,
    width: usize,
    height: usize,
}

impl Region {
    /// The texture's region as pixels of `atlas`, or an error if any of it
    /// is outside the atlas or the atlas has fewer bytes than its size says.
    fn in_atlas(
        atlas: &CachedAtlas,
        x: f32,
        y: f32,
        width: f32,
        height: f32,
    ) -> Result<Self, String> {
        let outside = || {
            format!(
                "region {width}x{height} at ({x}, {y}) is outside its {}x{} atlas",
                atlas.width, atlas.height
            )
        };
        // A region is whole, non-negative pixels: a fraction is dropped.
        let pixels = |value: f32| -> Option<usize> {
            (value.is_finite() && value >= 0.0 && value <= u32::MAX as f32)
                .then_some(value as usize)
        };
        let (Some(x), Some(y), Some(width), Some(height)) =
            (pixels(x), pixels(y), pixels(width), pixels(height))
        else {
            return Err(outside());
        };
        let (atlas_width, atlas_height) = (atlas.width as usize, atlas.height as usize);
        let fits = x
            .checked_add(width)
            .is_some_and(|right| right <= atlas_width)
            && y.checked_add(height)
                .is_some_and(|bottom| bottom <= atlas_height);
        if !fits {
            return Err(outside());
        }
        let atlas_bytes = atlas_width
            .checked_mul(atlas_height)
            .and_then(|pixels| pixels.checked_mul(4));
        if atlas_bytes.is_none_or(|bytes| bytes > atlas.data.len()) {
            return Err(format!(
                "a {}x{} atlas has only {} bytes",
                atlas.width,
                atlas.height,
                atlas.data.len()
            ));
        }
        Ok(Self {
            x,
            y,
            width,
            height,
        })
    }
}

/// The RGBA8 pixels of `region`, which [`Region::in_atlas`] checked against
/// `atlas`.
fn crop_rgba(atlas: &CachedAtlas, region: Region) -> Vec<u8> {
    let row_bytes = region.width * 4;
    let mut out = Vec::with_capacity(row_bytes * region.height);
    for row in region.y..region.y + region.height {
        let start = (row * atlas.width as usize + region.x) * 4;
        out.extend_from_slice(&atlas.data[start..start + row_bytes]);
    }
    out
}

pub(super) fn register(m: &mut ModuleBuilder<'_>) {
    m.named_function(
        "texture_to_rgba",
        &["tex"],
        |tex: ManagedObject| -> Result<(i64, i64, Vec<u8>), String> {
            if tex.handle().is_none() {
                return Err("null texture".into());
            }
            let rt = hao_godot::runtime().map_err(|e| e.to_string())?;
            readback_atlas(rt, &tex).or_else(|_| readback_direct(rt, &tex))
        },
    );

    m.named_function(
        "texture_to_rgba_direct",
        &["tex"],
        |tex: ManagedObject| -> Result<(i64, i64, Vec<u8>), String> {
            if tex.handle().is_none() {
                return Err("null texture".into());
            }
            let rt = hao_godot::runtime().map_err(|e| e.to_string())?;
            readback_direct(rt, &tex)
        },
    );

    m.named_function("resolve_image_bindings", &[], || -> Result<(), String> {
        let rt = hao_godot::runtime().map_err(|e| e.to_string())?;
        hao_godot::engine::texture2d::resolve_all(rt).map_err(|e| e.to_string())?;
        hao_godot::engine::image::resolve_all(rt).map_err(|e| e.to_string())?;
        hao_godot::engine::rendering_server::resolve_all(rt).map_err(|e| e.to_string())?;
        hao_godot::engine::atlas_texture::resolve_all(rt).map_err(|e| e.to_string())?;
        // Build and resolve the compound extraction method here, on the
        // script thread, so the game thread only ever calls it through a
        // cached pointer: resolving it takes loader calls a thread in
        // cooperative mode (inside a hook on compiled code) can't make.
        hao_godot::engine::image::warm_compound(rt).map_err(|e| e.to_string())?;
        tracing::info!("godot::image: all bindings resolved and compound method warmed");
        Ok(())
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A `width` x `height` atlas whose pixel at (x, y) is `[x, y, 0, 255]`.
    fn atlas(width: u32, height: u32) -> CachedAtlas {
        let mut data = Vec::new();
        for y in 0..height {
            for x in 0..width {
                data.extend_from_slice(&[x as u8, y as u8, 0, 255]);
            }
        }
        CachedAtlas {
            width,
            height,
            data: data.into(),
        }
    }

    #[test]
    fn a_crop_is_the_regions_pixels() {
        let atlas = atlas(8, 4);
        let region = Region::in_atlas(&atlas, 5.0, 1.0, 2.0, 2.0).unwrap();
        assert_eq!(
            crop_rgba(&atlas, region),
            [5, 1, 0, 255, 6, 1, 0, 255, 5, 2, 0, 255, 6, 2, 0, 255]
        );
        // The whole atlas is a region of itself.
        let whole = Region::in_atlas(&atlas, 0.0, 0.0, 8.0, 4.0).unwrap();
        assert_eq!(crop_rgba(&atlas, whole), &atlas.data[..]);
    }

    #[test]
    fn a_region_outside_the_atlas_is_an_error() {
        let atlas = atlas(8, 4);
        for (x, y, width, height) in [
            (7.0, 0.0, 2.0, 1.0),
            (0.0, 3.0, 1.0, 2.0),
            (-1.0, 0.0, 2.0, 2.0),
            (0.0, 0.0, 70000.0, 70000.0),
            (0.0, 0.0, f32::INFINITY, 1.0),
            (f32::NAN, 0.0, 1.0, 1.0),
            (3.0e9, 3.0e9, 3.0e9, 3.0e9),
        ] {
            let result = Region::in_atlas(&atlas, x, y, width, height);
            assert!(result.is_err(), "{width}x{height} at ({x}, {y})");
        }
    }

    #[test]
    fn an_atlas_with_too_few_bytes_is_an_error() {
        let short = CachedAtlas {
            width: 8,
            height: 4,
            data: vec![0u8; 16].into(),
        };
        assert!(Region::in_atlas(&short, 0.0, 0.0, 1.0, 1.0).is_err());
    }

    #[test]
    fn a_cached_atlas_is_shared_not_copied() {
        let atlas = atlas(8, 4);
        let again = atlas.clone();
        assert!(Arc::ptr_eq(&atlas.data, &again.data));
    }
}
