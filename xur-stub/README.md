# xur-stub

[![crates.io](https://img.shields.io/crates/v/xur-stub)](https://crates.io/crates/xur-stub)
[![docs.rs](https://img.shields.io/docsrs/xur-stub)](https://docs.rs/xur-stub)
[![license](https://img.shields.io/crates/l/xur-stub)](https://github.com/pigeonhands/xur/blob/master/LICENSE-MIT)

A shared library that runs [Xur](https://github.com/pigeonhands/xur) scripts
inside another process. Load it with `LD_PRELOAD`, inject it into a running
process, or have a proxy DLL load it, and the scripts can hook the process's
functions, call and hook the methods of its .NET, Mono or IL2CPP runtime, work
with Godot, Unity and Unreal, and draw over the game.

## Usage

Build the library:

```sh
cargo build --release -p xur-stub     # target/release/libxur_stub.so, xur_stub.dll on Windows
```

Write a script, `mod.xur`:

```rust,ignore
use std::io;
use std::native;
use std::stub::hooking;

fn stub_main() -> Result<()> {
    // `None` runs the real `cos`; `Some(value)` answers in its place.
    let hook = hooking::by_name("cos", |x: f64| -> Option<f64> {
        if x == 0.0 { Some(0.5) } else { None }
    })?;
    hook.apply()?;

    let cos = native::open("libm.so.6")?.bind::<fn(f64) -> f64>("cos")?;
    io::println("cos(0) = {}, cos(1) = {}", cos.call(0.0), cos.call(1.0));
    hook.remove()?;
    Ok(())
}
```

Run it in a program. The scripts run on threads of the stub's, so the program
starts up meanwhile and has to stay up long enough for them:

```sh
XUR_STUB_PATH=mod.xur LD_PRELOAD=target/release/libxur_stub.so sleep 1
```

```text
cos(0) = 0.5, cos(1) = 0.5403023058681398
```

For a game, add it to [`xur-stub.toml`](#which-script-runs-in-which-game-xur-stubtoml),
and give Steam the launch options this prints:

```sh
xur stub add-game "Slay the Spire 2"     # or the game's folder
```

The library is loaded into every program the first one starts. It does nothing in
the crash reporters games start, or in the programs you list in `XUR_SKIP_LOAD`
(`XUR_SKIP_LOAD=crashpad_handler,launcher`) in their place.

What the stub did, and what went wrong, is in `/tmp/xur-stub.log`. The ways to
load it (`xur stub inject`, `generate-proxy`, `add-needed`), where it looks for
scripts and the order it runs them in are in
[`xur.stub(7)`](https://github.com/pigeonhands/xur/blob/master/doc/man/man7/xur.stub.7),
and each module has its own page (`xur.std.stub.hooking(7)`, ...).
[`example/`](https://github.com/pigeonhands/xur/tree/master/xur-stub/example) has
scripts for each of them, and
[`example/hook_check/`](https://github.com/pigeonhands/xur/tree/master/xur-stub/example/hook_check)
tests every kind of hook in a real process.

## Which script runs in which game: `xur-stub.toml`

A config lists your games once, so a launcher's options never name a script. It
is `~/.config/xur/xur-stub.toml` (on Windows `%APPDATA%\xur\xur-stub.toml`).
`xur stub add-game` adds a game to it, with a script to start from; with
`--in-game-folder` it writes one in the game's folder instead. By hand:

```toml
[game.SlayTheSpire2]              # the executable's file name
script = "~/mods/sts2/main.xur"   # a file, or a directory of scripts

[game."Risk of Rain 2"]           # a name with spaces is quoted
script = "~/mods/ror2/main.xur"
proxy_dll = "winhttp"             # Windows games: see below
enabled = false                   # keep the entry, run nothing

[stub]                            # optional, for every game
log = true                        # false: don't write /tmp/xur-stub.log
linux = "~/src/xur/target/release/libxur_stub.so"
windows = "~/src/xur/target/x86_64-pc-windows-gnu/release/xur_stub.dll"
```

| Key | Meaning |
|---|---|
| `[game.NAME]` | The program with this file name. Case doesn't matter, and `.exe`, `.x86_64` and `.x86` can be left out. |
| `script` | What to run. `~` is your home directory; a relative path starts at the config's own folder. |
| `enabled` | `false` turns the game off: nothing runs in it. `true` when left out. |
| `proxy_dll` | For a Windows game under Proton: the library `xur stub launch` makes a proxy of in the game's folder, to load the stub. Left out, it installs nothing. |
| `[stub]` `log` | `false` keeps the stub from writing `/tmp/xur-stub.log`. `true` when left out. `XUR_STUB_LOG=0` or `=1` overrides it for one launch. |
| `[stub]` `linux`, `windows` | The stub libraries `xur stub launch` uses. |

A game's folder can have an `xur-stub.toml` of its own, beside the executable.
The first of these that names the game decides:

1. `XUR_STUB_PATH`
2. `xur-stub.toml` in the game's folder
3. your central `xur-stub.toml`, or the file `XUR_STUB_CONFIG` names in its place
4. a `xur-script` file (holding a script's path) or a `xur/` directory in the game's folder

If nothing runs, look in `/tmp/xur-stub.log`: a program without an entry leaves a
line with its name (`Megabonk.x86_64: no entry in ...`), and a mistake in the
config is shown with its line. [`example/xur-stub.toml`](https://github.com/pigeonhands/xur/blob/master/xur-stub/example/xur-stub.toml)
is a config to start from.

## What is the stub's, and what is not

The stub is the Xur side: it loads and runs the scripts, and turns their values,
closures and errors into what the libraries below take and give. What a module
does to the host is done by a crate that Rust code can use without it:

| Module | Built on | What that crate does |
| --- | --- | --- |
| `std::stub::hooking` | [`hooking`](https://docs.rs/hooking) | writes and removes the hooks, on a function's code or on a pointer slot, finds targets by symbol and byte pattern, and refuses a hook on code it wasn't made for |
| `std::stub::coreclr`, `std::stub::mono` | [`hao-runtime`](https://docs.rs/hao-runtime) | attaches to the runtime, finds methods, holds objects by handle, makes the calls that catch what a method throws, and keeps a hooked method's code from being replaced |
| `std::stub::mono::unity` | [`hao-mono-unity`](https://docs.rs/hao-mono-unity) | Unity's classes in a Mono game |
| `std::stub::godot` | [`hao-godot`](https://docs.rs/hao-godot) | runs work once a frame on the main thread of any Godot .NET game, and has its nodes and textures |
| `std::stub::il2cpp`, `std::stub::il2cpp_runtime` | [`hao-il2cpp-runtime`](https://docs.rs/hao-il2cpp-runtime) | the classes, fields and methods of a running IL2CPP game |
| `std::stub::il2cpp::unity` and below | [`hao-il2cpp-unity`](https://docs.rs/hao-il2cpp-unity) | Unity's main thread, time and types in such a game, and egui drawn by Unity |
| `std::stub::overlay` | [`runga`](https://docs.rs/runga) | hooks the renderer's present call and draws egui over the game |
| `std::stub::unreal` | [`unrealkit`](https://docs.rs/unrealkit) | finds and reads Unreal Engine's objects |

The stub's own part is what a script sees: a Xur function as a detour, with the
hooked function's arguments read into its parameters and its `Option` as the
answer; the call object (`hooking::Call`); the `*_proxy` attributes that fill a
struct with a class's fields and methods; and the log.

## As a library

A tool that checks or documents scripts links the crate and registers the same
modules. Nothing is loaded or hooked by doing so:

```rust
use std::path::Path;

use xur_resolve::Program;
use xur_span::MemoryFileLoader;

let source = r#"
    use std::stub::hooking;
    fn stub_main() -> Result<()> {
        hooking::by_name("getenv", |name: i64| -> Option<i64> { None })?.apply()?;
        Ok(())
    }"#;

let registry = xur_std::registry();
xur_stub::register_modules(&registry);
let (_program, diagnostics) = Program::load(
    Path::new("mod.xur"),
    Box::new(MemoryFileLoader::new([("mod.xur", source)])),
    Box::new(registry),
    Some(xur_std::PRELUDE),
)
.unwrap();
assert!(diagnostics.is_empty());
```

## Features

Everything is on by default. `init` starts the stub when it is loaded, and `jit`
compiles the scripts' hot functions. Each group of modules is a feature:
`hooking`, `hao-runtime` (CoreCLR), `mono`, `il2cpp-runtime`, `il2cpp-unity`,
`godot`, `egui`, `overlay` and `unreal`; `MODULE_FEATURES` maps module to
feature. The `xur-*` features (`xur-json`, `xur-re`, ...) pick parts of the
standard library. Without `init` the library does nothing until its
`xur_stub_run` is called.

Part of the [Xur](https://github.com/pigeonhands/xur) workspace.
