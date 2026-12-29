# Xur

A scripting language for security research — PoC development, binary
analysis, process inspection, and reverse engineering, with Rust-like
syntax and direct access to native tooling through
[facet](https://facet.rs) reflection.

[![crates.io](https://img.shields.io/crates/v/xur)](https://crates.io/crates/xur)
[![AUR](https://img.shields.io/aur/version/xur)](https://aur.archlinux.org/packages/xur)
[![license](https://img.shields.io/crates/l/xur)](LICENSE-MIT)

> **Status:** early development. Programs are parsed, have their names
> resolved across modules, compiled to bytecode and interpreted. A language
> server provides diagnostics, completions, go-to-definition, hover, inlay
> hints and find-references. Types are checked where they are written as the
> program runs, and inferred statically for the language server and
> `xur check`. An opt-in Cranelift JIT compiles hot numeric and recursive
> functions to native code.

## What it looks like

### Read a process's memory

```rust
use std::io;
use std::re::proc;

fn main() -> Result<()> {
    let handle = proc::open_current()?;
    let base = handle.modules()?[0].base;
    io::println("bytes at {}: {}", base.to_hex(), handle.read(base, 4)?.to_hex());
    Ok(())
}
```

### Decode x86 instructions

```rust
use std::io;
use std::re::asm::x86;

fn main() -> Result<()> {
    let code = std::bytes::from_list([0x90, 0x31, 0xC0, 0xC3]);
    let insns = x86::decode(64, code, 0x1000);

    for insn in insns {
        io::println("{}  {}  {}", insn.ip().to_hex(), insn, insn.mnemonic());
    }
    Ok(())
}
```

### Build a PE DLL

```rust
use std::io;
use std::re::pe;
use std::re::pe::ImageFileMachine;

fn main() -> Result<()> {
    let dll = pe::ImageDef::new_dll(ImageFileMachine::Amd64);
    let flags = pe::SectionFlags::CNT_CODE | pe::SectionFlags::MEM_EXECUTE | pe::SectionFlags::MEM_READ;
    dll.add_section(".text", flags, b"\xc3"); // a single `ret`
    let out = dll.write()?;
    io::println("built {} bytes, magic {}", out.len(), out.read_u16_le(0).to_hex());
    Ok(())
}
```

### Assemble, inject and execute remotely

```rust
use std::re::asm::x86;
use std::re::proc;

fn main() -> Result<()> {
    let mov = x86::insn(x86::Code::Mov_r32_imm32, x86::Register::EAX, 42)?;
    let ret = x86::insn(x86::Code::Retnq)?;
    let code = x86::encode(64, [mov, ret], 0)?;

    let child = std::process::spawn("sleep", ["10"])?;
    let handle = proc::open(child.pid(), "readwrite")?;

    let address = handle.inject_bytes(code)?;
    let result = handle.execute_remote(address, 0)?;
    std::io::println("result: {}", result); // 42

    child.kill()?;
    child.wait()?;
    Ok(())
}
```

### Inspect a .NET assembly

```rust
use std::io;
use std::re::dotnet;

fn main() -> Result<()> {
    let loaded = dotnet::parse(dotnet::new("Example").write()?)?;
    for ty in loaded.all_types() {
        io::println("{} {}", ty.kind(), ty.full_name());
        for method in ty.methods() {
            io::println("  method: {}", method.name());
        }
    }
    Ok(())
}
```

### Build a .NET assembly

```rust
use std::re::dotnet;
use std::re::dotnet::{ConsoleMethod, WellKnownMethod, WellKnownModule};

fn main() -> Result<()> {
    let sig = dotnet::sig;
    let module = dotnet::new("Hello", dotnet::ModuleKind::Console);

    // Reference System.Console (its public-key token comes from the enum) and
    // import Console.WriteLine(string) by its well-known identity — no
    // hand-written assembly, type or signature.
    module.add_assembly_ref(WellKnownModule::SystemConsole);
    let write_line = module.import_well_known_method(
        WellKnownMethod::Console(ConsoleMethod::WriteLineStr)
    )?;

    let body = {
        let e = dotnet::il::emitter();
        e.ldstr("Hello from Xur!");
        e.call(write_line);
        e.ldc_i4(0);
        e.ret();
        e.finish()
    };

    let main = dotnet::public_static_method("Main",
        sig::method_static(sig::int32(), [sig::sz_array(sig::string())]), body);
    let program = dotnet::static_class(module, "Hello", "Program");
    let entry = program.add_method(main);
    module.add_type(program);
    module.set_entry_point(entry);

    module.write_to_path("Hello.dll")?;
    Ok(())
}
```

## The language

Xur has Rust-like syntax — `let`, `fn`, `struct`, `enum`, `impl`, `match`,
`if`/`else`, closures, generics — but is dynamically checked: types you
write are enforced when a value arrives, leave them out and anything goes.
The whole syntax, with operator precedence, escapes and the rules for
bindings, is in [`xur.lang(7)`](doc/man/man7/xur.lang.7).

### Integer literals take the type they meet

Integers have widths (`u8` … `i64`, `usize`), and arithmetic wraps at the
width. A literal has none of its own until it meets a typed integer or a
written type, so arithmetic with it stays in the other operand's type:

```rust
let x: u8 = 200;
let y = x * 2;           // a u8: 400 wraps to 144
let z = x + 300;         // error: expected `u8`, found 300
let n = 1 + 2;           // still a literal, read as an i64
let w: u16 = n * 1000;   // a u16
```

Two typed integers of different widths give the wider type, signed if
either is.

### A variable keeps its type

What is assigned to a variable or parameter is converted to its type, as on
its `let`. That is the written type, or without one the type of the first
value. For another type, `let` the name again:

```rust
let x: f32 = 0.1;
let v = x;
v = v + x * 0.5;         // x * 0.5 is an f64; v rounds it to an f32
let small: u8 = 200;
small = 300;             // error: expected `u8`, found 300
let label = 1;
label = "one";           // error: expected `i64`, found `str`
let label = "one";       // fine: a new variable
```

A `let x;` takes the type of the first value assigned, `None` may become
`Some(5)`, and `[]` a list of anything. `let total = 0` is an integer: write
`0.0` for a total of floats.

A variable declared `_` may change type, and `#![dynamic_typing]` at the top of
a file lets all its variables without a written type do so. It says nothing of
the files that one imports.

```rust
let value: _ = 1;
value = "one";
```

### Lists know their type

A list's element type comes from its items, so a written `[T]` is checked
in constant time, and a typed list takes only items of its type:

```rust
let names = ["ada", "grace"];      // a [str]
let mixed = [1, "one"];            // untyped, shown [_]: holds anything
let data: [u8] = [0xde, 0xad];     // built as a [u8]
names.push(1);                     // error: can't add 1 to a `[str]`
let ints: [i64] = mixed;           // error: an untyped list; use `as [i64]`
let wide = data as [i64];          // a converted copy
```

An empty list, or one of integer literals, waits: the first item added or
list type written for it decides its type.

What `json::parse` gives is records, whatever the variable it goes in says, so
a list of structs is converted: `json::parse(text)? as [Host]`.

A struct's or enum's type arguments are checked too: `o: Option<Game>`
takes `Some(game)` or `None`, but not `Some(5)`. The check looks at the
fields written as a bare type parameter (`Some(T)`'s payload), so it costs
as much as the written type is deep, whatever the value holds.
[`example/lang/typed_lists.xur`](example/lang/typed_lists.xur) has the rules.

### A script file is a module: `use ::file`

A `use` path that starts with `::`, `self::` or `super::` loads a script
file and binds it, or an item of it:

```rust
use ::proxies::{self, Tab};   // <root>/proxies.xur: the module and its item `Tab`
use ::ui as draw;             // <root>/ui.xur, under the name `draw`
use ::net::http;              // <root>/net/http.xur
use self::helpers;            // helpers.xur beside this file
use super::util::clamp;       // an item of ../util.xur

fn main() {
    let state = proxies::GameState::new();
    draw::panel(state, Tab::Map);
}
```

| Starts with | Looks in |
| --- | --- |
| `::` | the project root: the directory of the script the program was started from (the working directory for `xur run -` and the REPL) |
| `self::` | the directory of the file the `use` is written in |
| `super::` | the directory above that one; `super::super::` one higher, and so on |

From there each name is the file `name.xur`, or else a directory that is
entered. A directory on its own is the `lib.xur` inside it, so
`use ::sts2::map;` is `sts2/map.xur` or, without that, `sts2/map/lib.xur`.
What follows the file is an item of it, which must be `pub`.

| Form | Loads | Binds |
| --- | --- | --- |
| `use ::proxies;` | `<root>/proxies.xur` | module `proxies` |
| `use ::ui as draw;` | `<root>/ui.xur` | module `draw` |
| `use ::ui::draw_panel;` | `<root>/ui.xur` | item `draw_panel` |
| `use ::proxies::{Player, Enemy as Foe};` | `<root>/proxies.xur` | `Player`, `Foe` |
| `use ::proxies::{self, Tab};` | `<root>/proxies.xur` | `proxies`, `Tab` |
| `use ::{proxies, ui as draw};` | both files | `proxies`, `draw` |
| `use ::net::http as h;` | `<root>/net/http.xur` | module `h` |
| `use self::helpers;` | `helpers.xur` beside the file | module `helpers` |
| `use super::util;` | `../util.xur` from the file | module `util` |
| `pub use ::proxies::Tab;` | `<root>/proxies.xur` | `Tab`, re-exported |
| `use std::re::dotnet as dn;` | nothing: `std` is a name in scope | `dn` |

Files are loaded before the program runs, each once however many files
use it, so two files may use each other. Nothing in a file runs when it is
loaded: a constant is computed the first time it is read. A path that
names no file is a compile error on the name that was not found. `as`
renames any `use`; there are no `*` imports. `::`, `self::` and `super::`
are written once, right after `use`, never inside the braces.
[`example/imports/`](example/imports) shows every form.

### Modules are values

```rust
use std;
use self::math;

fn main() {
    let io = std::io;
    let plugin = std::import("./plugins/" + "first.xur");
    for module in [math, plugin] {
        io::println("1 + 2 = {}", module.add(1, 2));
    }
}
```

`std::import` is an ordinary function, so the path can be computed at
runtime and the module stored like any other value. It gives the same
module as a `use` of the same file. A relative path is relative to the file
of the code that calls it, and a member reached through a module value
(`module.add`) is looked up when the line runs, `pub` or not.

### Errors are values: `Result` and `?`

`Option` and `Result` are ordinary enums, with their methods (`unwrap`,
`map`, `is_ok`, ...) written in Xur in the
[prelude](crates/xur-std/prelude/). `?` returns early with the `Err` or
`None`, otherwise unwraps the value.

```rust
fn main() -> Result<(), str> {
    let config = std::fs::read_to_string("config.txt")?;
    std::io::println("{}", config);
    Ok(())
}
```

### Control over memory layout

Structs can specify C ABI layout, alignment, endianness and field offsets —
useful for parsing binary formats and interacting with native structures.

```rust
#[repr(C)]
#[endian(Little)]
struct Header {
    magic: u32
    #[field(offset=8)] payload_size: u32
}

let data = Header { magic: 0xdeadbeef, payload_size: 256 }.to_bytes();
let parsed = std::mem::from_bytes::<Header>(data);
```

Layouts can also be constructed at runtime from field specifications:

```rust
let entry = std::reflect::Layout::new("Entry").field("id", u16).bytes("name", 8).packed();
```

### Typed pointers

`p as *Header` says what is at an address, and so does a declared `*Header`
variable, parameter or field. Its fields are then read and written in place,
each access touching only that field's bytes:

```rust
let page = std::mem::alloc_page(4096);
let header = page as *Header;
header.payload_size = 256;         // writes 4 bytes at page + 8
io::println("{}", header.magic);   // reads 4 bytes at page
let copy = *header;                // the whole struct, as it is now
```

A `next: *Node` field is followed with `node.next.next`. `*p` reads a number
through a `*u32`. Moving a pointer (`p + 4`, `p.offset(4)`) counts bytes and
keeps its type. A null pointer raises; for any other address, that the memory
is there is up to the program.

A pointer from a process handle works the same way, in that process:

```rust
let game = std::re::proc::open(pid, "readwrite")?;
let player = game.pointer(address) as *Player;
player.health = 100;               // written into the game
io::println("{}", player.weapon.ammo);   // `weapon: *Weapon` is followed there
```

There an address with nothing at it raises. Functions that work on this
process's memory, such as `mem::write_bytes`, refuse such a pointer.

### Threads, channels and sockets

```rust
let (sender, receiver) = std::sync::channel();
std::thread::spawn(|| sender.send(6 * 7).unwrap());
io::println("{}", receiver.recv().unwrap()); // 42

// `join` raises the thread's error; one nothing joins goes to stderr.
let answer = std::thread::spawn(|| 6 * 7).join();

let listener = std::net::TcpListener::bind("127.0.0.1:7878").unwrap();
let (client, peer) = listener.accept().unwrap();
client.write(client.read_line().unwrap()).unwrap();
```

### Enum introspection

All enums — user-defined, `#[repr]`, and native — have built-in methods:

```rust
enum Color { Red  Green  Blue }

Color::Red.to_str()      // "Red"
Color::from_str("Red")   // Some(Color::Red)
Color::len()             // 3
Color::values()          // [Color::Red, Color::Green, Color::Blue]
```

A `#[repr(u8)]` (or other integer) enum's variants are integers in
arithmetic and comparisons, and `as` converts both ways: `Size::Large as
u8`, `2 as Size`.

See the full set of language features in the
[`example/lang/`](example/lang) directory.

## The standard library

`std` is written in Rust and registered like any other native module. Large
modules are lazy: they are only built if a program uses them.

| Module         | Contents                                                                 |
| -------------- | ------------------------------------------------------------------------ |
| `std`          | `import(path)`, `try_import(path)`, `panic(format, ...)`, `argv()`       |
| `std::io`      | `print`, `println`, `eprint`, `eprintln` with `{}` placeholders          |
| `std::io::c`   | ANSI colours: `red`, `green`, `yellow`, `blue`, `magenta`, `cyan`, `bold`, `dim` |
| `std::fmt`     | `format(template, args...)`                                              |
| `std::fs`      | `read_to_string`, `read`, `write`, `write_bytes`, `exists`, `remove`, `read_dir`, `create_dir_all`, `File` |
| `std::path`    | `join`, `parent`, `file_name`, `stem`, `extension`, `is_dir`, `is_file`, `exists`, `absolute` |
| `std::net`     | `TcpListener`, `TcpStream`, `UdpSocket`, `UnixListener`, `UnixStream`   |
| `std::http`    | `get`, `post`, `put`, `patch`, `delete`; `Response` with `status`, `is_success`, `text`, `json`, `headers` (an error status is a `Response`, not an `Err`) |
| `std::json`    | `parse(text)`, `stringify(value)`                                        |
| `std::regex`   | `Regex` with `is_match`, `find`, `find_all`, `captures`, `replace`, `split` |
| `std::thread`  | `spawn`, `sleep`, `JoinHandle::join`                                     |
| `std::process` | `spawn(program, args)` an OS child process; `Process::pid/kill/wait`     |
| `std::sync`    | `channel`, `Sender::send`, `Receiver::recv`, `try_recv` |
| `std::math`    | `sqrt`, `pow`, `abs`, `min`, `max`, `floor`, `ceil`, `sin`, `cos`, `atan2`, `ln`, `log2`, `PI`, `E`, `clamp`, `lerp` |
| `std::env`     | `get`, `set`, `remove`, `vars`, `current_dir`, `home_dir`, `exe_path`    |
| `std::random`  | `int`, `float`, `bool`, `choice`, `shuffle`, `bytes`                     |
| `std::hash`    | `crc32`, `sha256`, `sha256_bytes`, `md5`                                 |
| `std::mem`     | `size_of::<T>()`, `align_of::<T>()`, `from_bytes::<T>()`, `to_bytes`, `alloc_page`, `protect`, `free_page`; `view(addr, len)`, a range of memory read and written in place |
| `std::ptr`     | `null`, `from_int`, `to_int`, `offset`, pointer arithmetic; `*p` and `p.field` on a typed pointer (`p as *Header`) |
| `std::native`  | `open` a shared library and `call` its functions — typed (`bind::<fn(..)->..>`) or dynamic (`function().arg().ret().build()`); `bytes` arguments are the script's own buffer, structs pass by value (`struct_type`), variadic functions are prepared with `with_variadic_types`, a `Signature` is a value, a `CallStub` is the generated code a call goes through, `struct_layout`/`Type.layout` give C layouts, `read`/`write` one native value at an address, `find`/`find_symbol`/`loaded_libraries`/`mapped_libraries`/`containing` look things up without loading; `callback::<fn(..)->..>(f)` is a function pointer that runs a script function, for native code that takes one (a `qsort` comparison, an event handler) |
| `std::reflect` | `fields`, `get`, `set`, `methods`, `call`, `variant`, `has_field`, `has_method`; `layout::<T>()`, `Layout`; `func::{name, params, param_names, param_types, return_type, calls}` inspect a function value, `calls` giving its static call graph |
| `std::jit`     | `available`, `explain` (why a function and its callees would or would not compile), `compile` (force-compile now), `eligible`, `code`, `signature` (emit a pure scalar function as standalone, position-independent machine code) |
| `std::any`     | `type_name::<T>()`, `type_name_val()`                                    |
| `std::cell`    | `new(value)`: a `Cell` shared between closures and threads, with `get` and `set` |
| `std::decimal` | exact decimal numbers: construction from integers, floats and strings, rounding, arithmetic |
| `std::xur`     | `invoked_by()`: which host runs the script (`"cli"`, `"stub"`, `"web"`) |
| `std::cli`     | argument parsing (`parse`), prompts (`prompt`, `confirm`, `select`, `password`, `editor`), `table` |
| `std::log`     | structured logging: `trace`, `debug`, `info`, `warn`, `error`, `subscriber` |
| `std::time`    | `Instant`, `Duration`, `now`, `elapsed`, `sleep`                         |
| `std::datetime`| `now`, `utc_now`, formatting, parsing (RFC 3339, custom)                 |
| `std::assert`  | `is_eq`, `is_ne`, `is_true`, `is_false`, `fail`                         |
| `std::gui`     | desktop GUI with [egui](https://docs.rs/egui): `run(title, fn(ui))`, `Ui` with `label`, `button`, `checkbox`, `slider_*`, `text_edit`, `window`, `collapsing`, `group`, `horizontal`, `scroll` / `scroll_with_id`; on an egui `Ctx`, `window(title, fn(ui))`, `show(gui::Window::new(title).anchor(..).size(..).open(cell), fn(ui))` for placed, sized, closable windows, and `area(name, x, y, fn(ui))` for undecorated widgets |
| `std::re`      | binaries with [pewter](https://docs.rs/pewter) (`pe`, `elf`), live processes with [procodile](https://docs.rs/procodile) (`proc`), x86 disassembly/assembly with [iced-x86](https://docs.rs/iced-x86) (`asm::x86`), .NET assemblies with [hao](https://docs.rs/hao) (`dotnet`), and Unity Il2Cpp with [hao-il2cpp](https://docs.rs/hao-il2cpp) (`dotnet::il2cpp`) |

Built-in values have methods too: lists (`push`, `pop`, `get`, `map`,
`filter`, `sort`, `sort_by`, `find`, `reduce`, `enumerate`, `zip`,
`flatten`, `slice`, `any`, `all`, `sum`, `min`, `max`, `join`, ...),
strings (`split`, `trim`, `find`, `rfind`, `slice`, `chars`,
`starts_with`, `replace`, `to_upper`, `pad_left`, `pad_right`, ...),
numbers (`abs`, `pow`, `to_hex`, ...), bytes (`read_u32_le`, `write_u16_be`,
...) and records (`set_field`, `set_method`, `keys`, `values`).

### Feature flags

Modules backed by heavyweight external crates, and modules that need a host
OS, are behind Cargo features so embedders only compile what they need (and
can register their own versions instead, e.g. a sandboxed `std::fs`). All are
enabled by default except `re-dotnet-obf-integrity` and `re-dotnet-obf-signing`.

| Feature | Modules | Backing crate |
| ------- | ------- | ------------- |
| `fs` | `std::fs`, filesystem queries in `std::path` (`exists`, `is_file`, `is_dir`, `absolute`) | |
| `process` | `std::process` | |
| `env` | `std::env` | |
| `net` | `std::net` | |
| `thread` | `std::thread` | |
| `time` | `std::time` | |
| `log` | `std::log` | tracing, tracing-subscriber |
| `ptr` | `std::ptr` | |
| `mem-native` | raw memory in `std::mem` (`alloc_page`, `protect`, `read_bytes`, `write_bytes`, `view`, `free_page`) and following typed pointers | libc / windows-sys |
| `mem-scan` | `std::mem::scan` and `scan_all` (byte patterns over memory or a buffer) | rekit |
| `native` | `std::native` — call native shared-library functions | native |
| `os` | all of the above | |
| `cli` | `std::cli` | pico-args, inquire, comfy-table |
| `http` | `std::http` | ureq |
| `http-api` | `std::http` without a transport: the host sets one (as the browser build does) | |
| `regex` | `std::regex` | regex |
| `datetime` | `std::datetime` | chrono |
| `json` | `std::json` | serde, serde_json |
| `gui` | `std::gui` | eframe (egui) |
| `egui-widgets` | the `Ui` widgets of `std::gui` without a window, for hosts that bring their own egui context | egui |
| `rust_decimal` | `std::decimal` | rust_decimal |
| `re-image` | `std::re` (pe, elf) | pewter |
| `re-proc` | `std::re::proc` | procodile |
| `re-asm` | `std::re::asm` | iced-x86 |
| `re-dotnet` | `std::re::dotnet` | hao |
| `re-dotnet-il2cpp` | `std::re::dotnet::il2cpp` | hao-il2cpp |
| `re-dotnet-runtime` | `std::re::dotnet::runtime` | hao-runtime |
| `re-dotnet-vm` | `std::re::dotnet::vm` (running IL without a runtime) | hao-vm |
| `re-dotnet-obf` | `std::re::dotnet::obf`; `re-dotnet-obf-integrity` and `re-dotnet-obf-signing` add the protections that need cryptography | hao-obf |
| `re-dotnet-deob` | `std::re::dotnet::deob` | hao-deob |
| `re-dotnet-nuget` | `std::re::dotnet::nuget` (assemblies from NuGet, into memory) | miniz_oxide |
| `re-demangle` | `demangle`, `demangle_itanium` and `demangle_msvc` in `std::re` | rekit (cpp_demangle, msvc-demangler) |
| `re-unreal` | nothing in `xur-std` itself: `std::stub::unreal` is registered by `xur-stub`, with its `unreal` feature | |
| `random` | `std::random` | rand |
| `hash` | `std::hash` | sha2, md-5, crc32fast |
| `re` | all `re-*` features | |

```sh
# Minimal build — no optional modules:
cargo build -p xur-std --no-default-features

# Just .NET assembly support:
cargo build -p xur-std --no-default-features --features re-dotnet
```

## Examples

There are complete programs in [`example/`](example):

| Example | Shows |
| ------- | ----- |
| [`re/proc/read.xur`](example/re/proc/read.xur) | reading a process's memory by address |
| [`re/proc/typed_pointers.xur`](example/re/proc/typed_pointers.xur) | structs in another process, read and written through `*T` |
| [`re/proc/modules.xur`](example/re/proc/modules.xur) | listing a process's loaded modules |
| [`re/proc/regions.xur`](example/re/proc/regions.xur) | walking mapped memory regions and protection flags |
| [`re/proc/inject.xur`](example/re/proc/inject.xur) | loading a shared library into another process |
| [`re/image/build.xur`](example/re/image/build.xur) | building a PE image in memory |
| [`re/image/fields.xur`](example/re/image/fields.xur) | reading PE header fields through facet |
| [`re/image/loaded.xur`](example/re/image/loaded.xur) | parsing a PE/ELF from this process |
| [`re/image/edit.xur`](example/re/image/edit.xur) | editing a loaded image (add section, patch, write) |
| [`re/image/sections.xur`](example/re/image/sections.xur) | editing a PE section's data by name, and giving the written file a valid checksum |
| [`re/image/resources.xur`](example/re/image/resources.xur) | a PE image's resources as a tree, by type, name and language |
| [`re/image/dynamic.xur`](example/re/image/dynamic.xur) | an ELF file's dynamic section by tag name, its search paths and symbol visibility |
| [`re/image/elf_build.xur`](example/re/image/elf_build.xur) | building an ELF `.so` and a forwarding proxy |
| [`re/image/proxy.xur`](example/re/image/proxy.xur) | a PE built from its headers, forwarder exports, and forwarding proxies for a PE and an ELF |
| [`re/asm/decode.xur`](example/re/asm/decode.xur) | decoding x86-64 bytes into instructions |
| [`re/asm/encode.xur`](example/re/asm/encode.xur) | decoding and re-encoding instructions |
| [`re/asm/format.xur`](example/re/asm/format.xur) | formatting instructions with operand details |
| [`re/asm/inspect.xur`](example/re/asm/inspect.xur) | inspecting instruction properties |
| [`re/asm/call_ptr.xur`](example/re/asm/call_ptr.xur) | calling assembled code via a function pointer |
| [`re/asm/jit.xur`](example/re/asm/jit.xur) | assembling, injecting, and executing code remotely |
| [`re/dotnet/dump.xur`](example/re/dotnet/dump.xur) | listing types and methods in a .NET assembly |
| [`re/dotnet/wellknown.xur`](example/re/dotnet/wellknown.xur) | matching types against well-known system types |
| [`re/dotnet/new.xur`](example/re/dotnet/new.xur) | creating a .NET assembly from scratch |
| [`re/dotnet/constants.xur`](example/re/dotnet/constants.xur) | constants of fields, parameters and properties, and declared accessibility |
| [`re/dotnet/il.xur`](example/re/dotnet/il.xur) | emitting IL bytecode for a .NET method |
| [`re/dotnet/format.xur`](example/re/dotnet/format.xur) | instructions as text, with branch targets by offset or by index, and written offsets |
| [`re/dotnet/csharp.xur`](example/re/dotnet/csharp.xur) | generating C# source from a .NET assembly |
| [`re/dotnet/runtime.xur`](example/re/dotnet/runtime.xur) | reading a .NET runtime header |
| [`re/dotnet/il2cpp.xur`](example/re/dotnet/il2cpp.xur) | reading Unity Il2Cpp metadata |
| [`re/dotnet/vm_intrinsics.xur`](example/re/dotnet/vm_intrinsics.xur) | answering the BCL calls a static IL run makes, passing the rest to the built-in handler |
| [`re/dotnet/vm.xur`](example/re/dotnet/vm.xur) | evaluating IL statically: no runtime, nothing executed |
| [`re/dotnet/vm_debug.xur`](example/re/dotnet/vm_debug.xur) | stepping through a method in the IL evaluator |
| [`re/dotnet/vm_limits.xur`](example/re/dotnet/vm_limits.xur), [`vm_opcode.xur`](example/re/dotnet/vm_opcode.xur), [`vm_pinvoke.xur`](example/re/dotnet/vm_pinvoke.xur), [`vm_providers.xur`](example/re/dotnet/vm_providers.xur), [`vm_purity.xur`](example/re/dotnet/vm_purity.xur), [`vm_report.xur`](example/re/dotnet/vm_report.xur) | the IL evaluator's limits, opcode and P/Invoke handlers, providers, purity rules and run report |
| [`re/dotnet/cfg.xur`](example/re/dotnet/cfg.xur) | a method body as basic blocks |
| [`re/dotnet/tokens.xur`](example/re/dotnet/tokens.xur) | following the tokens and offsets a decompiler shows back to members |
| [`re/dotnet/callees.xur`](example/re/dotnet/callees.xur) | the resolved call targets of a method body |
| [`re/dotnet/emit.xur`](example/re/dotnet/emit.xur) | emit helpers for well-known methods, constructors and special names |
| [`re/dotnet/enums.xur`](example/re/dotnet/enums.xur) | the target runtime, special names, call kinds, binding flags and exception constructors as enum values |
| [`re/dotnet/pdb.xur`](example/re/dotnet/pdb.xur) | writing a portable PDB and reading a method's source mapping back |
| [`re/dotnet/load_options.xur`](example/re/dotnet/load_options.xur) | options for parsing and loading assemblies |
| [`re/dotnet/resolve_deps.xur`](example/re/dotnet/resolve_deps.xur) | resolving a module's assembly references with a callback |
| [`re/dotnet/nuget.xur`](example/re/dotnet/nuget.xur) | assemblies from NuGet, into memory |
| [`re/dotnet/obf.xur`](example/re/dotnet/obf.xur), [`obf_passes.xur`](example/re/dotnet/obf_passes.xur), [`obf_scope.xur`](example/re/dotnet/obf_scope.xur) | obfuscating an assembly, choosing the passes, and protecting only some methods |
| [`re/dotnet/deob.xur`](example/re/dotnet/deob.xur), [`deob_passes.xur`](example/re/dotnet/deob_passes.xur) | deobfuscating an assembly, and choosing the passes |
| [`re/dotnet/il2cpp_disasm.xur`](example/re/dotnet/il2cpp_disasm.xur) | disassembling the methods of a Unity Il2Cpp game binary |
| [`re/dotnet/il2cpp_proxy.xur`](example/re/dotnet/il2cpp_proxy.xur) | typed proxies for game classes with `#[il2cpp_proxy]` |
| [`native/call_libc.xur`](example/native/call_libc.xur) | calling functions in a native shared library |
| [`native/callback.xur`](example/native/callback.xur) | passing script functions to native code as function pointers |
| [`cell/shared_state.xur`](example/cell/shared_state.xur) | state shared between closures and threads with cells |
| [`decimal/decimal.xur`](example/decimal/decimal.xur) | exact decimal arithmetic |
| [`bytes/bytes.xur`](example/bytes/bytes.xur) | building and parsing a binary format with `bytes` |
| [`reflect/layout.xur`](example/reflect/layout.xur) | memory layouts: packed structs, endianness, runtime fields |
| [`reflect/reflect.xur`](example/reflect/reflect.xur) | listing fields, calling methods |
| [`reflect/endianness.xur`](example/reflect/endianness.xur) | big/little endian byte conversion |
| [`reflect/parse_bytes.xur`](example/reflect/parse_bytes.xur) | parsing bytes into structs with layouts |
| [`reflect/func.xur`](example/reflect/func.xur) | function reflection, including the static call graph (`func::calls`) |
| [`reflect/types_as_values.xur`](example/reflect/types_as_values.xur) | types as first-class values |
| [`mem/sizes.xur`](example/mem/sizes.xur) | struct sizes and alignment |
| [`mem/to_bytes.xur`](example/mem/to_bytes.xur) | struct to/from bytes |
| [`mem/typed_pointers.xur`](example/mem/typed_pointers.xur) | reading and writing struct fields in memory |
| [`mem/view.xur`](example/mem/view.xur) | reading and writing a range of memory in place |
| [`lang/main.xur`](example/lang/main.xur) | most of the language, using `math.xur` |
| [`lang/structs.xur`](example/lang/structs.xur) | structs and enum variants with named fields |
| [`lang/types.xur`](example/lang/types.xur) | generics, `T!`, `@` record mode, type inference |
| [`lang/coerce.xur`](example/lang/coerce.xur) | struct coercion with `as` and `try_cast` |
| [`lang/checking.xur`](example/lang/checking.xur) | what `xur check` reports, and what it allows |
| [`lang/typed_lists.xur`](example/lang/typed_lists.xur) | lists that know their element type; `as [T]` |
| [`lang/patterns.xur`](example/lang/patterns.xur) | pattern matching |
| [`lang/if_let.xur`](example/lang/if_let.xur) | `if let`, with `else` and `else if let` |
| [`lang/maps.xur`](example/lang/maps.xur) | hash maps |
| [`lang/records.xur`](example/lang/records.xur) | anonymous records |
| [`lang/fn_types.xur`](example/lang/fn_types.xur) | function types and higher-order functions |
| [`lang/decorators.xur`](example/lang/decorators.xur) | decorator syntax |
| [`lang/pointers.xur`](example/lang/pointers.xur) | pointer types, arithmetic and dereferencing |
| [`lang/bitwise.xur`](example/lang/bitwise.xur) | bitwise operators and masks |
| [`lang/integers.xur`](example/lang/integers.xur) | integer widths, and literals taking the type they meet |
| [`lang/repr_enums.xur`](example/lang/repr_enums.xur) | repr enums |
| [`lang/enum_methods.xur`](example/lang/enum_methods.xur) | enum `to_str`, `from_str`, `len`, `values` |
| [`lang/try_custom.xur`](example/lang/try_custom.xur) | custom `#[try(unwrap)]` enums |
| [`lang/bytes.xur`](example/lang/bytes.xur) | byte manipulation |
| [`lang/logging.xur`](example/lang/logging.xur) | structured logging |
| [`lang/ord_chr.xur`](example/lang/ord_chr.xur) | character ordinals and conversion |
| [`lang/env.xur`](example/lang/env.xur) | environment variables |
| [`lang/random.xur`](example/lang/random.xur) | random numbers, choice, shuffle |
| [`lang/hash.xur`](example/lang/hash.xur) | CRC32, SHA-256, MD5 hashing |
| [`lang/list_methods.xur`](example/lang/list_methods.xur) | sort, find, reduce, zip, slice, and more |
| [`lang/string_methods.xur`](example/lang/string_methods.xur) | find, slice, chars, insert, pad, trim |
| [`lang/math_expanded.xur`](example/lang/math_expanded.xur) | trig, log, rounding, constants, lerp |
| [`json/`](example/json) | JSON parsing and struct coercion |
| [`http/get.xur`](example/http/get.xur) | HTTP GET request |
| [`http/post_json.xur`](example/http/post_json.xur) | HTTP POST with JSON body |
| [`cli/parse.xur`](example/cli/parse.xur) | argument parsing |
| [`cli/prompts.xur`](example/cli/prompts.xur) | interactive prompts |
| [`cli/subcommand.xur`](example/cli/subcommand.xur) | CLI subcommands |
| [`cli/args.xur`](example/cli/args.xur) | raw argument access |
| [`cli/editor.xur`](example/cli/editor.xur) | opening an external editor |
| [`gui/hello.xur`](example/gui/hello.xur) | desktop GUI with egui |
| [`gui/windows.xur`](example/gui/windows.xur) | multiple OS-level windows sharing state |
| [`sync/channels.xur`](example/sync/channels.xur) | threads sending results back over a channel |
| [`net/echo_server.xur`](example/net/echo_server.xur) | a TCP echo server |
| [`datetime/now.xur`](example/datetime/now.xur) | current date and time |
| [`regex/match.xur`](example/regex/match.xur) | regex pattern matching |
| [`time/bench.xur`](example/time/bench.xur) | benchmarking with `std::time` |
| [`jit/`](example/jit) | programs the JIT compiles, one feature each; [`jit/jit.xur`](example/jit/jit.xur) drives the compiler from a script with `std::jit` (and emits standalone machine code); [`jit/disable_jit.xur`](example/jit/disable_jit.xur) shows the switches that turn it off |
| [`imports/main.xur`](example/imports/main.xur) | loading script files with `use`: `::`, `self::`, `super::`, `as`, groups and `pub use` re-exports (run as `xur run example imports/main.xur`) |
| [`module/plugin_load.xur`](example/module/plugin_load.xur) | dynamic imports and module introspection |
| [`re/demangle.xur`](example/re/demangle.xur) | C++ name demangling (Itanium + MSVC) |
| [`re/aob_scan.xur`](example/re/aob_scan.xur) | in-process AOB pattern scanning |
| [`re/unreal/discover.xur`](example/re/unreal/discover.xur) | UE4/UE5 object discovery via `LD_PRELOAD` |
| [`xur-stub/example/hello.xur`](xur-stub/example/hello.xur) | minimal stub injection |
| [`xur-stub/example/hooking.xur`](xur-stub/example/hooking.xur) | inline function hooking — detour a function with a xur function, two hooks on one function |
| [`xur-stub/example/tracing.xur`](xur-stub/example/tracing.xur) | structured logging with `std::log` |
| [`xur-stub/example/overlay_draw.xur`](xur-stub/example/overlay_draw.xur), [`overlay_windows.xur`](xur-stub/example/overlay_windows.xur) | shapes and text, and several egui windows, on any game's screen |
| [`xur-stub/example/game_inspector.xur`](xur-stub/example/game_inspector.xur) | in-process Unity Il2Cpp game inspector via `LD_PRELOAD` |
| [`xur-stub/example/egui_overlay.xur`](xur-stub/example/egui_overlay.xur) | egui overlay inside a Unity Il2Cpp game |
| [`xur-stub/example/il2cpp_hooks.xur`](xur-stub/example/il2cpp_hooks.xur) | patterns for hooking Il2Cpp methods: block, log, change arguments or the result |
| [`xur-stub/example/mono_hello.xur`](xur-stub/example/mono_hello.xur) | attaching to a Unity game that embeds Mono |
| [`xur-stub/example/godot.xur`](xur-stub/example/godot.xur) | whether a process is a Godot .NET game, by its modules |
| [`xur-stub/example/godot_scene.xur`](xur-stub/example/godot_scene.xur) | the live node tree of any Godot .NET game, in an overlay |
| [`xur-stub/example/megabonk/`](xur-stub/example/megabonk/) | Megabonk (Unity Il2Cpp) trainer mod with egui overlay |
| [`xur-stub/example/ror2/`](xur-stub/example/ror2/) | Risk of Rain 2 (Unity Mono) trainer mod with egui overlay |
| [`xur-stub/example/sts2/`](xur-stub/example/sts2/) | Slay the Spire 2 (Godot CoreCLR) trainer mod with egui overlay |
| [`sts2_discover.xur`](xur-stub/example/sts2_discover.xur), [`ror2_discover.xur`](xur-stub/example/ror2_discover.xur), [`megabonk_discover.xur`](xur-stub/example/megabonk_discover.xur), [`megabonk_disasm.xur`](xur-stub/example/megabonk_disasm.xur) | finding a game's classes and methods in its files, without starting it (`xur run`) |
| [`xur-stub/example/hook_check/`](xur-stub/example/hook_check/) | self-reporting checks of every kind of hook, on libc and on real CoreCLR, Mono and IL2CPP games |

## In-process injection with xur-stub

[`xur-stub`](xur-stub) is a shared library (`cdylib`) that embeds the
Xur VM: once loaded into a process it compiles and runs `.xur` scripts
inside the target, with full access to the process's memory and modules.
There are four ways to get it loaded:

1. **[`xur stub launch`](#starting-a-game-xur-stub-launch)** — start a game with the stub preloaded (`LD_PRELOAD`), from Steam or a shell.
2. **[`xur stub inject`](#attach-time-injection-xur-stub-inject)** — attach to an already-running process via ptrace.
3. **[`xur stub generate-proxy`](#proxy-loading-xur-stub-generate-proxy)** — a proxy DLL/`.so` the game loads in place of a real library it depends on.
4. **[`xur stub add-needed`](#direct-loading-xur-stub-add-needed)** — patch the game's own ELF to depend on the stub directly.

The stub builds for Linux and for Windows (`--target x86_64-pc-windows-gnu`, as
for a Windows game under Proton).

```sh
cargo build --release -p xur-stub

# A single file, or a directory (its main.xur, or else every script in it):
XUR_STUB_PATH=xur-stub/example/hello.xur LD_PRELOAD=target/release/libxur_stub.so sleep 1
```

The stub does nothing in the crash reporters games start. `XUR_SKIP_LOAD`
replaces that list with one of your own (`XUR_SKIP_LOAD=crashpad_handler,launcher`),
or with none (`XUR_SKIP_LOAD=`).

Script code runs under the Cranelift JIT: the stub's `jit` feature is on by
default, unlike `xur`'s. Each JIT decision — a function compiled, or left to the
interpreter and why — is then written to the stub log (`/tmp/xur-stub.log`),
the stub's equivalent of `xur run --jit-events`.

### Starting a game: `xur stub launch`

Add the game to [`xur-stub.toml`](#which-script-runs-in-which-game-xur-stubtoml),
and give Steam the same launch options for every game (Properties > General >
Launch options):

```sh
xur stub add-game "Slay the Spire 2"
xur stub launch -- %command%          # the launch options
```

It adds the stub to `LD_PRELOAD`, so Steam's overlay keeps working, and then
becomes the game's process. If something is wrong (no stub, a mistake in the
config), the game starts without the stub, and `/tmp/xur-stub.log` says why.

**Windows games (Proton).** The line is the same. A `.exe` can't be preloaded
into, so it loads the stub through a proxy of a DLL it uses. Name that DLL in the
game's entry, `proxy_dll = "winhttp"`, and `launch` puts three files in the game's
folder: the proxy (`winhttp.dll`), Proton's own (`winhttp_orig.dll`) and
`xur_stub.dll`. It updates them when Proton or the stub changes, and sets
`WINEDLLOVERRIDES`. It never replaces a DLL it didn't make: if another mod loader
has a `winhttp.dll` there, it says so and starts the game without the stub, and
you pick another DLL the game loads, such as `version`. To undo it, delete the
three files. Without `proxy_dll` nothing is written, and only the script's path is
passed on, for a folder you set up yourself. 64-bit games only.

The Windows stub is in the releases, or build it with `cargo build --release -p
xur-stub --target x86_64-pc-windows-gnu`; `[stub] windows` says where it is.

| Option | |
|---|---|
| `--script PATH` | run this script, whatever the config says |
| `--example NAME` | run an example that comes with xur, such as `sts2`; `xur stub examples` lists them |
| `--config PATH` | read this config in place of the central one |
| `--stub PATH` | load this stub library |

`xur stub launch-options` prints the line to paste, with the full path of `xur`
where Steam wouldn't find it. For one game, it also says if its entry is off or
its script is missing, and with `--env` it prints plain variables, for a launch
that doesn't need `xur`:

```console
$ xur stub launch-options --env SlayTheSpire2
XUR_STUB_PATH=/home/me/mods/sts2/main.xur LD_PRELOAD="$LD_PRELOAD":/usr/lib/libxur_stub.so %command%
```

By hand, keep the `"$LD_PRELOAD":` part: without it Steam's overlay is dropped.

### Which script runs in which game: `xur-stub.toml`

A config lists your games once, so a launcher's options never name a script. It
is `~/.config/xur/xur-stub.toml` (on Windows `%APPDATA%\xur\xur-stub.toml`), and
`xur stub add-game` writes it for you:

```console
$ xur stub add-game "Risk of Rain 2"
added game."Risk of Rain 2" to /home/me/.config/xur/xur-stub.toml
wrote /home/me/.config/xur/Risk of Rain 2/main.xur, a script to start from

launch options for Steam:
xur stub launch -- %command%
```

Give it the name Steam shows (case and symbols don't matter), the game's folder, or
its executable where a folder has several. It finds
the executable's name, and for a Windows game a DLL to load the stub through. It
only adds to the end of the file, and writes no script where there is one. 32-bit
games and Windows Unreal games are refused, as `launch` can't start those.

| Option | |
|---|---|
| `--script PATH` | run this script, and write none |
| `--example NAME` | run an example that comes with xur, such as `sts2` |
| `--in-game-folder` | write an `xur-stub.toml` in the game's folder instead, and the script in `xur/` there |
| `--config PATH` | add to this config in place of the central one |

By hand, a config is:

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
config is shown with its line. [`xur-stub/example/xur-stub.toml`](xur-stub/example/xur-stub.toml)
is a config to start from.

### Attach-time injection: `xur stub inject`

The same stub can be injected into an **already-running** process instead of
preloaded at launch — useful when you can't set launch options or want to attach
mid-session:

```sh
xur stub path                               # print the resolved libxur_stub.so
xur stub inject <script.xur> --pid <PID>
xur stub inject <script.xur> --name <process-name>
```

`inject` `dlopen`s the stub into the target (via ptrace) and runs the script on a
background thread — the same `ctor()` → `stub_main()` path as `LD_PRELOAD`. The
stub is auto-located next to the `xur` binary or on the system library path
(override with `--stub`). By default it is mapped with the target's own loader
(`dlopen`); `--manual` maps it manually (no linker registration) but can't set up
general-dynamic TLS, so it won't load a TLS-using cdylib like the stub — keep the
default here.

Injection needs ptrace permission: on most distros `sudo sysctl
kernel.yama.ptrace_scope=0`, run `xur` with `sudo`, or grant it `CAP_SYS_PTRACE`.
Linux x86-64 only.

### Proxy loading: `xur stub generate-proxy`

A third way to load the stub, for when neither `LD_PRELOAD` nor ptrace injection
is convenient: generate a **proxy library** the game loads in place of a real
library it already depends on (DLL/`.so` proxying, as ReShade does). The proxy
forwards the real library's exports to a renamed copy and imports the stub, so
the OS loader auto-loads the stub, which runs the script.

```sh
# Generate a proxy from the real library (PE .dll or ELF .so); by default it
# defers to a copy named <name>_orig. Then swap the proxy in for the real one:
xur stub generate-proxy dxgi.dll --out dxgi-proxy.dll
mv dxgi.dll dxgi_orig.dll && mv dxgi-proxy.dll dxgi.dll

# ELF works the same way (the _orig default keeps the full soname):
xur stub generate-proxy libfoo.so.1 --out libfoo-proxy.so.1
mv libfoo.so.1 libfoo_orig.so.1 && mv libfoo-proxy.so.1 libfoo.so.1
```

The proxy matches the real library's format. A **PE** proxy forwards every export
to the renamed copy and imports the stub. An **ELF** proxy is a `DT_NEEDED` shared
object naming the renamed copy and the stub — ELF symbol scope is flat, so the
game resolves the real library's symbols transitively (no per-symbol thunks).

Flags: `--out <path>` (required) names the proxy; `--forward-to <module>` overrides
the renamed-copy name the proxy defers to (default `<name>_orig`); `--stub <name>`
overrides the stub module to import/depend on (default `xur_stub.dll` for PE,
`libxur_stub.so` for ELF). Point the stub at a script with `XUR_STUB_PATH` or a `xur/` directory beside the game.

An ELF proxy has no symbol versions (`.gnu.version*`), so it may not do for a
library whose users bind versioned symbols.

### Direct loading: `xur stub add-needed`

For an ELF game you can skip the proxy entirely and edit the game's own library
to depend on the stub directly (like `patchelf --add-needed`):

```sh
# Add a DT_NEEDED on libxur_stub.so to the game's own .so, then swap it in:
xur stub add-needed libgame.so --out libgame.patched.so
mv libgame.so libgame.orig.so && mv libgame.patched.so libgame.so
```

The loader then auto-loads `libxur_stub.so` whenever the game loads that library
(it must be findable: beside it, in an `RPATH`/`RUNPATH`, or on `LD_LIBRARY_PATH`).
This grows `.dynstr` and uses a spare `.dynamic` slot for the new entry, leaving
the original segments in place. `--out <path>` names the edited library; `--stub
<soname>` overrides the dependency added (default `libxur_stub.so`). ELF only — for
PE, use `generate-proxy`.

However it is loaded, the stub compiles and runs the scripts on threads of its
own and never holds the host up. A script can define `fn ctor()`, which runs
first (e.g. to install hooks), and `fn stub_main()` or `fn main()` for the
payload. The host may be past the start of its `main` by then: a script that
must act before a certain call of the host hooks that call.

The stub adds extra modules for game engines:

| Module | Feature flag | Contents |
| ------ | ------------ | -------- |
| `std::stub::il2cpp` | `il2cpp-runtime` | live Il2Cpp class/field/method access (read/write fields, invoke methods) |
| `std::stub::il2cpp::unity` | `il2cpp-unity` | Unity Il2Cpp type trees and method hooks |
| `std::stub::il2cpp::unity::time` | `il2cpp-unity` | `scale`, `set_scale`, `delta`, `frame_count` |
| `std::stub::il2cpp::unity::egui` | `egui` | egui rendering inside a Unity game |
| `std::stub::il2cpp_runtime` | `il2cpp-runtime` | Il2Cpp runtime reflection (static) |
| `std::stub::mono` | `mono` | live embedded-Mono class/field/method access + method hooks (e.g. Risk of Rain 2) |
| `std::stub::mono::unity` | `mono` | common UnityEngine wrappers for Mono games (`Transform`, `GameObject`, `Component`, `Vector3`, …) |
| `std::stub::godot` | `godot` | live Godot node/object access + engine reflection |
| `std::stub::coreclr` | `hao-runtime` | CoreCLR/.NET runtime reflection and method hooks |
| `std::stub::overlay` | `overlay` | `draw(fn(Canvas))` / `clear()`: shapes and text on the game's screen, under the egui windows (ESP boxes, crosshairs) |
| `std::stub::overlay::egui` | `overlay` | egui overlay rendering (runga): `run(fn(ctx))` hands each frame's `std::gui` `Ctx`, for any number of windows and areas |
| `std::stub::hooking` | `hooking` | inline function hooking (a xur function or address as the detour; `create_as::<fn(..)>` for a declared signature or another convention; targets by address, symbol, byte pattern (`at_pattern`) or module offset (`at_offset`); pointer-slot hooks on imports and tables of functions; several hooks on one function) |
| `std::stub::unreal` | `unreal` | Unreal Engine introspection |

(Logging is `std::log` from xur-std, available to any script.) See
[`xur-stub/example/`](xur-stub/example/) for complete examples, including a Unity
game trainer, egui overlay, Godot inspector, and hooking demo.

## Extending Xur with Rust

Any Rust function whose argument and return types implement `Facet` can be
registered, and any `#[derive(Facet)]` type becomes a Xur type whose values
are the Rust values themselves:

```rust
use facet::Facet;

#[derive(Facet, Clone)]
struct Point { x: f64, y: f64 }

let registry = xur_std::registry();
registry
    .module("geo")
    .function("distance", |a: Point, b: Point| (a.x - b.x).hypot(a.y - b.y))
    .ty::<Point>("Point")
    .function("new", |x: f64, y: f64| Point { x, y }) // Point::new(1.0, 2.0)
    .method("norm", |p: &Point| p.x.hypot(p.y)) //     p.norm()
    .method_mut("scale", |p: &mut Point, k: f64| { p.x *= k; p.y *= k }); // in place
```

Arguments are converted from Xur values (range-checking integers) and
results back: `Option` and `Result` become the prelude's enums, `Vec`s
become lists, and so on. A module can be registered lazily with
`registry.lazy_module(path, |m| ...)`, and functions that need the running
program, like `std::import`, take a `Context` instead.

## How it works

```text
source ─▶ lexer ─▶ parser ─▶ AST ─▶ name resolution ─▶ bytecode ─▶ VM
                                    (follows imports)   (lowered on first call)
```

The bytecode is a control-flow graph of basic blocks over virtual
registers, shaped like Cranelift's IR so that the opt-in JIT compiles the
same code the interpreter runs; see [ARCHITECTURE.md](ARCHITECTURE.md) for
the whole journey. `xur debug` shows each stage:

```console
$ xur debug bytecode example/lang/math.xur
...
fn div (captures: 0, params: 2, registers: 8)
  bb0:
    check r0: u32
    check r1: u32
    r3 = 0
    branch r1 == r3 ? bb1 : bb2
  ...
```

| Command                    | Shows                                                    |
| -------------------------- | -------------------------------------------------------- |
| `xur run <file>`           | runs the program's `main`                                |
| `xur check <file>`         | the mistakes found in the program without running it     |
| `xur debug tokens <file>`  | the tokens of one file                                   |
| `xur debug ast <file>`     | the syntax tree of one file                              |
| `xur debug resolve <file>` | what every name in the program refers to                 |
| `xur debug bytecode <file>`| the bytecode of every function in one file               |
| `xur debug api`            | every native module of the build, with its functions and types (`--json` for tools) |
| `xur debug jit <file>`     | what the JIT would do with each function, and why        |
| `xur repl`                 | an interactive prompt                                    |
| `xur stub ...`             | gets the stub into another process ([above](#in-process-injection-with-xur-stub)) |
| `xur lsp`                  | starts the language server (stdio)                       |

Errors, at compile time or at runtime, are shown as annotated source
snippets. Like rustc, the parser and resolver recover from errors, so every
mistake in a file is reported in one run.

## Editor support

`xur lsp` is a language server over stdio (also built as its own binary,
`xur-lsp`, for editors that want one: `cargo install xur-lsp`) that provides:

- **Diagnostics** — errors and warnings on open, change and save,
  including the type errors `xur check` reports
- **Completions** — names and `module::` paths, and after `expr.` the
  fields and methods of the value's type with their signatures
- **Go-to-definition** — jump to where a name is defined
- **Hover** — what a name refers to, a variable's or field's inferred type,
  and a method's signature for its receiver (`fn Option<str>.unwrap() -> str`)
- **Inlay hints** — the inferred type of every binding (`let`, `for`,
  `match` arms, closure parameters) and of each line of a split method
  chain, and the parameter names of call arguments
- **Find references** — all uses of a definition
- **Document symbols** — the outline of a file: functions, structs with
  their fields, enums with their variants, impl blocks with their methods
- **Signature help** — the parameters of the function or method being
  called, with the one the cursor is on marked
- **`use ::file` imports** — go-to-definition and hover on each segment of
  a `use` path (the file, then the item in it), completion of file names
  after `use ::`, `self::` and `super::` and of a file's public items after
  its name, and `module.` completion on an imported file

Every open file is analysed together with the files it imports, as edited
in the editor and not as saved. A file that is opened alone is checked
with the project root `xur run` would give it: the nearest directory above
it that has a `main.xur`, else its own directory. Changes are analysed
after a short pause in typing, off the thread that answers requests.

The server also knows the stub's modules (`std::stub::hooking`,
`std::stub::il2cpp`, `std::stub::godot`, ...), so scripts written to run
inside a process through `xur-stub` get the same help. They link in the
stub's game-hooking dependencies; build without the `lsp-stub` feature
of `xur` (or the `stub` feature of `xur-lsp`) to leave them out.

The types come from static inference (`xur-types`), which follows generics
through method chains (`opt.map(|s| s.len())` is an `Option<i64>`), gives
closures their parameter types from the callee, and reads native functions'
signatures from the registry. Xur still checks types at runtime; where
nothing can be known statically a type is shown as `_`.
[`example/lang/inference.xur`](example/lang/inference.xur) shows what an
editor displays.

## Static checking

`xur check <file>` finds, without running the program, the mistakes it is
sure to hit when it gets to them:

```
$ xur check example.xur
Error: no field `prise` on `Item`
    ╭─[ example.xur:10:28 ]
    │
 10 │     io::println("{}", item.prise);
    │                            ──┬──
    │                              ╰──── unknown field
    │
    │ Note: a field with a similar name exists: `price`
────╯
error: could not type-check `example.xur` due to 1 error(s)
```

- a value of the wrong type where a type is written — a parameter, return
  type, annotated `let`, struct field or constant — compared all the way
  in, so `let xs: [i64] = ["a"]` is an error, and an untyped list where a
  list type is written;
- an item of the wrong type added to a typed list (`push`, `insert`,
  `xs[i] = v`);
- a method or field the value's type doesn't have, with the closest name
  when one is a likely misspelling;
- a variable given a value of another type than its first;
- the wrong number of arguments, and calls of values that aren't functions.

The check is gradual. It allows what the runtime converts (any integer
width for another, a record for a struct). `--strict` also reports branches or
list elements that disagree. The same errors show in an editor through
`xur lsp`, and `xur run --checked` prints them as warnings before running;
plain `xur run` skips the check, which costs start-up time on big programs.
[`example/lang/checking.xur`](example/lang/checking.xur) walks through it.

## Documentation

Manpages are in [`doc/man/`](doc/man): `xur(1)` for the CLI,
`xur.lang(7)` for the syntax of the language, and
`xur.std(7)` plus per-module pages (`xur.std.fs(7)`, `xur.std.http(7)`,
...) for the standard library. See also
[ARCHITECTURE.md](ARCHITECTURE.md) for the compiler pipeline.

## Crates

| | Crate | Purpose |
|-|-------|---------|
| [![crates.io](https://img.shields.io/crates/v/xur)](https://crates.io/crates/xur) | [`xur`](xur) | CLI tool, and a library that re-exports the other crates |
| [![crates.io](https://img.shields.io/crates/v/xur-stub)](https://crates.io/crates/xur-stub) | [`xur-stub`](xur-stub) | in-process stub (LD_PRELOAD / inject / proxy / add-needed) |
| [![crates.io](https://img.shields.io/crates/v/xur-span)](https://crates.io/crates/xur-span) | [`xur-span`](crates/xur-span) | Source map, spans and interned symbols |
| [![crates.io](https://img.shields.io/crates/v/xur-errors)](https://crates.io/crates/xur-errors) | [`xur-errors`](crates/xur-errors) | Diagnostics and rendered error snippets |
| [![crates.io](https://img.shields.io/crates/v/xur-ast)](https://crates.io/crates/xur-ast) | [`xur-ast`](crates/xur-ast) | Syntax tree types and visitor |
| [![crates.io](https://img.shields.io/crates/v/xur-parser)](https://crates.io/crates/xur-parser) | [`xur-parser`](crates/xur-parser) | Lexer and recursive-descent parser |
| [![crates.io](https://img.shields.io/crates/v/xur-resolve)](https://crates.io/crates/xur-resolve) | [`xur-resolve`](crates/xur-resolve) | Module loading and name resolution |
| [![crates.io](https://img.shields.io/crates/v/xur-types)](https://crates.io/crates/xur-types) | [`xur-types`](crates/xur-types) | Static type inference for tools (language server, type checker) |
| [![crates.io](https://img.shields.io/crates/v/xur-bytecode)](https://crates.io/crates/xur-bytecode) | [`xur-bytecode`](crates/xur-bytecode) | Register-based bytecode IR and lowering |
| [![crates.io](https://img.shields.io/crates/v/xur-runtime)](https://crates.io/crates/xur-runtime) | [`xur-runtime`](crates/xur-runtime) | Values, native registry and facet conversions |
| [![crates.io](https://img.shields.io/crates/v/xur-vm)](https://crates.io/crates/xur-vm) | [`xur-vm`](crates/xur-vm) | Bytecode interpreter |
| [![crates.io](https://img.shields.io/crates/v/xur-jit)](https://crates.io/crates/xur-jit) | [`xur-jit`](crates/xur-jit) | Cranelift JIT (opt-in `jit` feature) |
| [![crates.io](https://img.shields.io/crates/v/xur-std)](https://crates.io/crates/xur-std) | [`xur-std`](crates/xur-std) | Standard library, prelude and native modules |
| [![crates.io](https://img.shields.io/crates/v/xur-macros)](https://crates.io/crates/xur-macros) | [`xur-macros`](crates/xur-macros) | `xur_quote!`, for writing macro expanders in Rust |
| [![crates.io](https://img.shields.io/crates/v/xur-lsp)](https://crates.io/crates/xur-lsp) | [`xur-lsp`](crates/xur-lsp) | Language server behind `xur lsp` |
| [![crates.io](https://img.shields.io/crates/v/xur-wasm)](https://crates.io/crates/xur-wasm) | [`xur-wasm`](crates/xur-wasm) | Xur in the browser: wasm-bindgen session, in-memory fs, `web` rendering |

## Development

```sh
cargo test --workspace
cargo clippy --workspace --all-targets -- -D warnings
cargo fmt --check
```

### Profiling

The `profiling` feature builds an in-process CPU profiler (no `perf`/root
needed). It works on Unix only; on other platforms the feature builds but
does nothing. Set `XUR_PROFILE` to an output path; the extension picks the format —
`.svg` (flamegraph), `.folded` (collapsed stacks), or `.json` (a self-time
ranking plus folded stacks):

```sh
cargo build --profile profiling --features profiling
XUR_PROFILE=flame.svg target/profiling/xur run script.xur
```

`benchmark/` compares the interpreter against CPython with saved, timestamped
results (`benchmark/run.sh`) and generates flamegraphs (`benchmark/flamegraph.sh`).

### PGO (optimized release build)

Release builds already use thin LTO. For a further, profile-guided step — the
other half of what makes distro CPython fast — `benchmark/pgo-build.sh` builds
an instrumented `xur`, runs a representative workload (the benchmark cases plus
every standalone `example/lang` script, for broad coverage), and rebuilds with
the collected profile:

```sh
rustup component add llvm-tools-preview   # once, for llvm-profdata
./benchmark/pgo-build.sh                  # -> an optimized target/release/xur
./benchmark/run.sh                        # measure it
```

On a recursive-`fib` (call-bound) workload this roughly halves the gap to
CPython (~4.1× → ~2.3×), while the tight-loop and field cases stay about the
same. PGO optimises whatever it profiles, so retune the workload in the script
for your own hot paths. The result is **not** reproduced by a plain
`cargo build --release` — re-run the script to refresh it.

### JIT (experimental)

The `jit` feature adds a Cranelift JIT, off by default. Functions opt in with a
`#[jit(...)]` attribute:

- `#[jit(always)]` — compile on first call,
- `#[jit(eager)]` — compile before the function is ever called,
- `#[jit(never)]` — never compile.

A function with no `#[jit]` attribute is compiled automatically once it gets
hot (adaptive hotpath detection): after 100 calls, or when its loops have gone
round about 6400 times (counted roughly, 1024 at a time). A loop that gets hot
goes on in compiled code while it is running, so one in `main` is compiled too,
and so is one in a closure. The loop is compiled by itself, for the types its
variables hold at that moment, and the interpreter carries on after it; the
function it is in is compiled by its next call. A generic function's loops stay
interpreted. Two inner attributes on the **entrypoint** file turn this off
program-wide (imported modules included):

- `#![disable_jit]` — the JIT is off entirely; no function is ever compiled,
  even one marked `#[jit(always)]`.
- `#![disable_auto_jit]` — only the adaptive hotpath detection is off (as the
  `XUR_JIT=off` environment variable does); an explicit `#[jit(...)]` still
  compiles.

```sh
cargo build --release -p xur --features jit
```

A build without the feature has no JIT: `#[jit(...)]` is accepted and every
function is interpreted. An embedder asks with `Vm::jit_available()`, which
says why not when the answer is no (no feature, `#![disable_jit]`, or a VM
with an instruction budget, which compiled code does not count against), and
chooses with `Vm::set_jit_mode(JitMode::Off | ExplicitOnly | Adaptive {
call_threshold })`. Calls are counted per VM, so a function the host calls
often gets hot like one the script calls.

A hot function is compiled by the call that got it hot, which waits for the
compiler. A host that runs scripts on a thread with a deadline, such as one
frame of a game, can move that work to a thread the VM starts for it: with the
`jit-background` feature, `Vm::set_jit_thread(JitThread::Background)` has the
call go on interpreting, and later calls run the compiled code once it is
ready. That goes for closures too, and for a running loop, which changes over
once its code is ready.
Functions marked `#[jit(always)]` or `#[jit(eager)]` are still compiled by
their first call. `xur-stub` is built with the feature and compiles in the
background by default; the `xur` CLI has it as an opt-in feature of the same
name. In both, the `XUR_JIT` environment variable chooses: `sync` for the
calling thread, `background` for the VM's own. `xur run --jit-events` prints
how long each compile took.

Compiled code is fastest where it knows the type of what it works on. That
takes no annotations for a variable given a struct or an enum
(`let p = Point { x: 1 }`), or a list of them: it has the type of what was built,
so its fields are plain numbers and its methods are called directly. A list of
integers is the exception, as `[1, 2]` has no width until something gives it
one.

Compiled code behaves as interpreted code does: an error has the same message,
kind and place, `InterruptHandle` stops a compiled loop, and a panic in a
native function unwinds to the embedder.

`xur debug jit <file>` prints what the JIT would do with each function, without
running the program (`--fn <path>` for one function, `--ir` to also print the
code it generates); `xur run --jit-events` prints each decision as it is made.
A function stays interpreted for one of these reasons, shown here as they are
printed (with example names):

- it is a closure body: closures are compiled on their own, once hot.
- its parameter types don't match its parameters
- parameter 0 has no type the JIT can hold
- it has no body
- `Next` control flow isn't supported: the way a block ends.
- the `Deref` instruction isn't supported: an operation with no native form
  yet (`*p` among them; `p.field` compiles).
- register r1 is used as both i64 and f64: one variable holds values of two
  native types; declare its type, or use two variables.
- the result of `f` has no type the JIT can hold
- an operator mixes i64 and f64 operands
- `BitAnd` on floats isn't supported
- the literal 300 doesn't fit its type `u8`
- `Add` on `()` isn't supported
- `Lt` on bools isn't supported: a bool has `==`, `!=`, `&&`, `||` and `!`;
  the interpreter raises the error for the others.
- a field read on a native scalar: likewise an index read, a pattern or a loop
  over a number; the interpreter raises the error.
- an `as` that builds a new heap value: `xs as [u8]`.
- a type conversion the JIT doesn't model
- a range bound that isn't a native integer
- a range loop over non-i64 values
- more than 256 heap values: held by one function.
- register r1 holds a heap value the JIT can't own
- an `as` cast from f64: to an integer type, or to a float type from an
  integer; or the conversion a declared type asks for, `let n: u32 = 0.5`.
- input r1 holds an untyped integer used as u8
- a u8 is computed from integers that may still be untyped: `let i = 200;
  i = i + 100;` computes as i64 until `i` has met a typed integer; declare the
  type of `i`.
- it returns an untyped integer on some paths only
- it holds the result of `f` as another type than that returns: the two are
  compiled together and disagree; give `f` a `-> T`.
- it is generic and builds a closure
- it negates a u8, which has no negative values: the interpreter raises the
  error.

An integer literal above `i64::MAX` is one of the unsupported instructions.
Any other number literal compiles as the type it is given: a declared one
(`let n: u32 = 0`), or for an integer that of the typed operand beside it
(`n + 1`). A float literal is an `f64`, so `a * 0.5` with an `f32` `a` is an
`f64`, compiled as interpreted; storing it in a variable declared `f32`
(`let half: f32 = a * 0.5`, or `half = a * 0.5` later) rounds it.
Compiled code holds each number at one fixed type. Where nothing declares
what a collection holds (`fn sum(xs: [_])`), a value of another width than the
code was compiled for raises a type error that says so, where the interpreter
would compute at the value's own width: declare the type (`xs: [u8]`) or mark
the function `#[jit(never)]`. An `f32` that reaches code working in `f64` is
the exception: it is taken as an `f64`, which holds every `f32` exactly.

The JIT compiles a numeric kernel to native code and falls back to the
interpreter for everything else: integer arithmetic (`+ - * / %`), bitwise ops
and shifts, `f32` and `f64` arithmetic and comparisons, control flow (loops, branches),
and direct calls to statically-known functions — including self- and mutual
recursion, compiled as direct native calls. A method call on a value declared as
a struct or enum (`game.bonus()` with `game: Game`) is such a direct call too,
when the type has that method and it isn't generic, and so is one on a
`match` arm's payload: with `o: Option<Game>`, `Some(game) => game.bonus()`. A tight integer loop and
recursive `fib` run tens of times faster than interpreted
([`benchmark/jit/`](benchmark/jit) has the measurements). Heap values (strings, lists, structs, enums) compile as
opaque values passed back to the VM. For a number or bool that is a short call:
a struct's field read or assigned, a list's item read or assigned, or a `push`
onto a list that has a type. A typed pointer is one too, but a number or
bool field read or written through it is a load or store at the field's offset,
fields of nested structs included (`ball.at.x`). It stays with the VM for a
`#[endian]` other than the machine's, for a field that is a pointer, `bytes` or
a whole struct, and for an integer value that needs a range check first (an `i64`
stored in a `u32` field). A closure's body compiles once it is hot,
for the types its inputs have then: a captured variable with a declared type
(a parameter, or `let game: Game`) keeps it, any other capture and any
parameter written without a type (`xs.filter(|x| x % 2 == 0)`) takes the type
of the value it holds, so arithmetic and method calls on it compile as they
would on a typed value. A call whose inputs have other types gets the closure
compiled for those too (up to four versions of one closure; past that such a
call interprets). A
closure that assigns a captured variable keeps the new value, as when
interpreted. A native method's result has the type it is registered with
(`data.read_u16_le(0)` is a `u16`, `s.len()` an `i64`), so arithmetic on it and
a `for i in 0..count` loop over it stay native.

A script can drive the compiler itself through [`std::jit`](#the-standard-library).
`jit::explain(f)` gives the verdict on a function and the functions it calls
directly — the same reasons listed above, as values — and `jit::compile(f)`
forces one to compile now. A *pure scalar kernel* — a function that is all
numbers, `bool`s and control flow, with no heap value, no call, and no operation
that would trap back through the VM (a division, a checked cast) — can also be
lifted out on its own: `jit::code(f)` emits it as a standalone,
position-independent machine-code blob with a natural C ABI (`jit::signature(f)`
gives that ABI as text, e.g. `extern "C" fn(i64, i64) -> i64`), and
`jit::eligible(f)` asks whether it can be. The bytes have no relocations, so
they run wherever they are copied — a payload with no VM behind it.
[`example/jit/jit.xur`](example/jit/jit.xur) shows all of it.

## License

Licensed under either of MIT or Apache-2.0, at your option.
