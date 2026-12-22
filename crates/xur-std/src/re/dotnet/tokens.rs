//! Navigating a module by the numbers a decompiler shows: raw metadata tokens
//! (`0x06000012`), IL offsets (`IL_002a`), and member references followed to
//! the definitions they name. Also where a .NET install and a game's managed
//! assemblies live on disk.
//!
//! ```text
//! let m = dotnet::parse(fs::read_bytes("Game.dll")?)?;
//! let token = m.lookup_token(0x06000012)?;          // MemberToken
//! let method = token.resolve_method(m)?;           // MethodEntry
//! let body = method.body()?;
//! let index = body.instruction_at_offset(0x2a)?;   // IL_002a -> index
//! ```
//!
//! These add methods to types `mod.rs` registers (`Module`, `MemberToken`,
//! `MethodBody`), through `ty_existing`, so it runs after them.

use std::path::Path;

use hao::dotnet::module::resolver::{PathAssemblyResolver, find_dotnet_root};
use xur_runtime::XurStr;
use xur_runtime::registry::ModuleBuilder;

use super::types::{DotnetField, DotnetMethodBody, DotnetMethodEntry, DotnetModule, DotnetToken};

pub(super) fn register(dotnet: &mut ModuleBuilder<'_>) {
    dotnet
        .ty_existing::<DotnetModule>()
        // The member a raw metadata token names (`0x06000012` is method row
        // 0x12), as dnSpy/ILSpy show it. Only a module read from an image has
        // its original tokens; `None` for one built in a script, a token it
        // never had, or a member since removed.
        .named_method(
            "lookup_token",
            &["token"],
            |m: &DotnetModule, token: i64| -> Option<DotnetToken> {
                let token = u32::try_from(token).ok()?;
                m.0.lock().unwrap().lookup_token(token).map(DotnetToken)
            },
        );

    dotnet
        .ty_existing::<DotnetToken>()
        // The method definition in `module` this token names: the method
        // itself, a generic instantiation's method, or the method a member
        // reference names by declaring type, name and signature. `None` for a
        // non-method token or a reference into another assembly.
        .named_method(
            "resolve_method",
            &["module"],
            |t: &DotnetToken, module: DotnetModule| -> Option<DotnetMethodEntry> {
                t.0.resolve_method(&module.0.lock().unwrap())
                    .map(DotnetMethodEntry)
            },
        )
        // The field definition in `module` this token names, as for
        // `resolve_method`.
        .named_method(
            "resolve_field",
            &["module"],
            |t: &DotnetToken, module: DotnetModule| -> Option<DotnetField> {
                t.0.resolve_field(&module.0.lock().unwrap())
                    .map(DotnetField)
            },
        );

    dotnet
        .ty_existing::<DotnetMethodBody>()
        // The index of the instruction at a byte offset (`IL_002a` is 0x2a),
        // or `None` when no instruction starts there.
        .named_method(
            "instruction_at_offset",
            &["offset"],
            |b: &DotnetMethodBody, offset: i64| -> Option<i64> {
                let offset = u32::try_from(offset).ok()?;
                // A body whose offsets can't be computed starts no
                // instruction anywhere.
                let index = b.0.instruction_at_offset(offset).ok()??;
                Some(index as i64)
            },
        );

    // The .NET install to use: `DOTNET_ROOT` if set, else the first standard
    // install location that has a `shared/Microsoft.NETCore.App` framework.
    dotnet.function("find_dotnet_root", || -> Option<String> {
        find_dotnet_root().map(|root| root.display().to_string())
    });
    // A game's managed-assembly folders: Unity's `<Game>_Data/Managed` and a
    // Godot .NET export's `data_<Game>_<platform>`, those that exist.
    dotnet.named_function(
        "find_game_managed_dirs",
        &["game_dir"],
        |game_dir: XurStr| -> Vec<String> {
            PathAssemblyResolver::find_game_managed_dirs(Path::new(&*game_dir))
                .into_iter()
                .map(|dir| dir.display().to_string())
                .collect()
        },
    );
}
