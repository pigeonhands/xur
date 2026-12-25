# xur-wasm

[![crates.io](https://img.shields.io/crates/v/xur-wasm)](https://crates.io/crates/xur-wasm)
[![docs.rs](https://img.shields.io/docsrs/xur-wasm)](https://docs.rs/xur-wasm)
[![license](https://img.shields.io/crates/l/xur-wasm)](https://github.com/pigeonhands/xur/blob/master/LICENSE-MIT)

Xur in the browser. A session owns an in-memory filesystem and runs
programs against it, with xur-std built without its host-OS modules and
these registered in their place:

- `std::fs` (and the filesystem half of `std::path`) over the in-memory
  filesystem, which is also the loader `std::import` and `use ::file`
  read from; the project root, where `use ::name;` looks for `name.xur`,
  is the root of the filesystem whichever folder the entry file is in
- `std::time` (via `web-time`) and `std::log` (to the run's stderr)
- `web`: builds HTML fragments (`row`, `col`, `grid`, `card`, `table`,
  `table_values`, `kv`, `hexdump`, `download`, …), collects what `web::show` renders, and
  sends structured events to the page with `web::emit`; input types
  (`Slider`, `TextArea`, `Select`, `File`, …) for widgets

On `wasm32` it exports a JavaScript class, `XurSession`. Everything else is
plain Rust and tested natively. [xur.sh](https://xur.sh) is built on it.

## Building the wasm module

wasm-bindgen exports from a dependency end up in the final module, so a
`cdylib` that re-exports this crate is all you need:

```toml
# Cargo.toml
[package]
name = "my-xur"
version = "0.1.0"
edition = "2024"

[lib]
crate-type = ["cdylib"]

[dependencies]
xur-wasm = "0.2"
```

```rust
// src/lib.rs
pub use xur_wasm::*;
```

Build for `wasm32-unknown-unknown` with these flags, e.g. in
`.cargo/config.toml`:

```toml
[target.wasm32-unknown-unknown]
rustflags = [
    # The interpreter recurses on the native stack; 1 MiB is far too small.
    "-C", "link-arg=-zstack-size=16777216",
    # getrandom (0.3 and later) needs its JS backend picked explicitly.
    "--cfg", 'getrandom_backend="wasm_js"',
]
```

Then build and generate the JavaScript bindings. `wasm-bindgen-cli` must be
the same version as the `wasm-bindgen` crate in your `Cargo.lock`:

```sh
rustup target add wasm32-unknown-unknown
cargo install wasm-bindgen-cli --version <version in Cargo.lock>

cargo build --release --target wasm32-unknown-unknown
wasm-bindgen target/wasm32-unknown-unknown/release/my_xur.wasm \
    --out-dir pkg --out-name xur --target web
# Optional, roughly halves the size: wasm-opt -O3 pkg/xur_bg.wasm -o pkg/xur_bg.wasm
```

`pkg/` now holds `xur.js` (an ES module), `xur_bg.wasm` and `xur.d.ts`.

## Using it from JavaScript

```js
import init, { XurSession } from './pkg/xur.js';

await init(); // fetches xur_bg.wasm next to xur.js

const session = new XurSession();
const enc = new TextEncoder();

// Files are bytes, at absolute paths. Scripts are files too.
session.put('/main.xur', enc.encode(`
use std::{fs, io};
fn main() -> Result<()> {
    let data = fs::read("/input.bin")?;
    io::println("{} bytes, starts {}", data.len(), data.slice(0, 2)?.to_hex());
    fs::create_dir_all("/out")?;
    fs::write("/out/report.txt", "done")?;
    web::show(web::hexdump(data));
    Ok(())
}`));
session.put('/input.bin', new Uint8Array([0x4d, 0x5a, 0x90, 0x00]));

const out = session.run('/main.xur');
console.log(out.ok, out.stdout); // true "4 bytes, starts 4d5a\n"

// Files the program wrote or removed, and their new contents:
for (const { path, kind } of out.changes) {
	if (kind === 'written') console.log(path, session.get(path)); // Uint8Array
}

session.free(); // release the wasm memory when you're done with it
```

### What a run returns

```ts
interface RunOutput {
	ok: boolean; // it compiled and `main` returned Ok / didn't raise
	stdout: string;
	stderr: string; // io::eprintln, std::log and runtime errors
	html: string[]; // each web::show(..), in order
	diagnostics: Diagnostic[];
	changes: { path: string; kind: 'written' | 'removed' }[];
	events: { name: string; data: unknown }[]; // each web::emit(..), in order
	millis: number;
}

interface Diagnostic {
	level: 'error' | 'warning';
	message: string;
	rendered: string; // the full report, with ANSI colours
	file: string | null;
	from: number; // UTF-16 offsets into `file`, as editors count
	to: number;
}
```

`rendered` is what the CLI prints; convert the ANSI colours for a page (or
strip them: `s.replace(/\x1b\[[0-9;]*m/g, '')`). `file`/`from`/`to` mark the
span in an editor.

### Stopping a program

A run blocks the thread it is on until the program returns, so a page
cannot interrupt one from the same worker. Give the session an instruction
budget and a program that never ends comes back by itself:

```js
session.set_instruction_budget(50_000_000);
session.put('/main.xur', enc.encode('fn main() { while true {} }'));
const out = session.run('/main.xur');
console.log(out.ok); // false
// A diagnostic (or stderr) says "the program used up its instruction budget".
```

The budget is for each run, not for the session. Endless recursion stops
the same way, at the call depth limit, before it can overflow the module's
stack.

### The session's methods

| Method | |
| --- | --- |
| `new XurSession()` | an empty filesystem |
| `put(path, bytes)` | add or replace a file (`Uint8Array`) |
| `get(path)` | a file's bytes, or `undefined` |
| `delete(path)` | remove a file or directory tree |
| `clear()` | remove everything |
| `list()` | every file path |
| `run(entry)` | compile and run `entry`'s `main`; a `RunOutput` |
| `set_event_handler(fn)` | call `fn({ name, data })` for each `web::emit` as it happens |
| `widget_schema(path)` | the form for a widget script's `web_widget`; a `WidgetSchema` |
| `call_widget(path, values)` | call `web_widget` with the form's values; a `RunOutput` |
| `call(path, function, value)` | call the script's `function` with `value` as its arguments (a `web::action` link); a `RunOutput` |
| `tokens(path)`, `ast(path)` | the lexer's / parser's output for one file: `{ text, diagnostics }` |
| `bytecode(entry)` | the compiled program's bytecode, as the VM runs it: `{ text, diagnostics }` |
| `check(entry, strict)` | type-checks the program without running it: a `Diagnostic[]`, empty if nothing is wrong. `strict` also reports what is only suspicious |
| `set_instruction_budget(n)` | limits each run to `n` bytecode instructions; a run that uses them up stops with an error. `undefined` removes the limit (the default) |
| `set_max_call_depth(n)` | how deeply calls may nest before a run stops with an error (1000 unless set, which suits the 16 MiB stack above) |
| `XurSession.modules()` | the modules programs can use, read from the registry; one that differs from the native module carries a note, as in `std::fs (in-memory)` |
| `XurSession.version()` | the xur version |

`put`, `delete` and `clear` aren't recorded in `changes`; only what a run
does is. Files persist across runs in the same session, so a script can
`use ::lib::util;` (or `std::import("lib/util.xur")`) a file you put
earlier, or read what the last run wrote. `use ::lib::util;` is
`/lib/util.xur` from every file; `use self::util;` is the `util.xur` in
the folder of the file that says it.

### Events from scripts

`web::emit(name, value)` sends structured data to the page rather than
HTML: `value` (a struct, record, map, list or plain value) arrives as JSON.
Each run's events are in `out.events`; to get them as they happen, during
a long run, set a handler:

```js
session.set_event_handler(({ name, data }) => console.log(name, data));
```

```rust
struct Progress { done: i64, of: i64 }
web::emit("progress", Progress { done: 3, of: 10 }); // { done: 3, of: 10 }
```

### Adding your own modules

A host can give scripts modules of its own: `Session::registry()` is the
registry every run of that session uses, so add to it once, before running.
From wasm, write your own `#[wasm_bindgen]` function that takes the
`XurSession` and reaches it through `session()`; `xur_wasm::xur` is the xur
this crate is built with.

```rust
use wasm_bindgen::prelude::*;
use xur_wasm::XurSession;

#[wasm_bindgen]
pub fn add_host_module(session: &XurSession) {
    let mut module = session.session().registry().module("host");
    module.function("greeting", || "hello from the page".to_owned());
}
```

### Widgets

A widget is a script with a `web_widget` function that returns a
`web::Node`. `widget_schema(path)` reads its parameters' types and describes
a form for them; `call_widget(path, values)` calls it with what the user
entered (an object by parameter name), and the node it returned is the last
item of the output's `html`.

```rust
struct Person { name: str, age: u8 }
struct Opts {
    #[range(0, 10)]
    #[label("How many")]
    count: web::Slider<u8>,

    #[options("table", "list")]
    view: web::Select,

    people: [Person],
}
fn web_widget(opts: Opts) -> web::Node {
    web::card("people", web::table_values(opts.people))
}
```

```ts
interface WidgetSchema {
	ok: boolean; // it compiles and has a web_widget
	error: string | null;
	params: Field[]; // one per parameter
	diagnostics: Diagnostic[];
}
interface Field {
	name: string;
	label: string; // #[label("...")], or the name
	placeholder?: string; // #[placeholder("...")]
	default?: unknown; // #[default(...)]
	doc?: string; // the field's /// doc comment (a script's or a Rust type's)
	input: Input;
}
type Input =
	| { kind: 'int'; ty: string; min: number; max: number } // the type's range, or #[range]
	| { kind: 'float' | 'bool' | 'str' | 'bytes' | 'map' | 'any' }
	| { kind: 'list'; of: Input; ordered?: true } // rows to add and remove; ordered: #[ordered(...)]
	| { kind: 'tuple'; items: Input[] }
	| { kind: 'struct'; name: string; fields: Field[] }
	// An enum's variants, a script's (`Shape { Empty, Circle(f64) }`) or a
	// Rust one's (obf::Protection); `fields` are a data variant's settings
	// (a struct input; positional fields are named 0, 1, ...), `docs` the
	// variants' /// doc comments.
	| {
			kind: 'enum';
			name: string;
			variants: string[];
			fields?: Record<string, Input>;
			docs?: Record<string, string>;
	  }
	| { kind: 'slider'; float: boolean; min: number; max: number; step: number }
	| { kind: 'select' | 'radio'; options: string[] } // #[options(...)]
	| { kind: 'text_area' | 'password' | 'color' | 'date' | 'hex' }
	| { kind: 'file'; current?: true } // #[current]: start as the file being viewed
	| { kind: 'unsupported'; ty: string };
```

Values are plain JSON: numbers, strings (hex for `bytes` and `web::Hex`,
`YYYY-MM-DD` for `web::Date`, `#rrggbb` for `web::Color`), an object for a
struct, an array for a list, a variant's name for an enum (or
`{ variant, fields }` for one with data, its settings by name), and
for a `web::File` either `{ name, path }` (a workspace file, read in the
worker so the page needn't copy it) or `{ name, base64 }` (an upload). Each
`web::` input type's `get()` returns the value (`web::File` also has
`name()`). A `web::File` marked `#[current]` should start as the file
being viewed, when there is one. On a list of enums, `#[default("A, B")]`
names the variants it starts with, and the page shows the list as one
checkbox per variant. `#[ordered("A", "B")]` on one puts its variants (and
the default) in that order, those it doesn't name after; the list is then
`ordered`, and the page should put a variant ticked in its place rather than
last.

### Action links

`web::action(label, function, value)` renders a link (`a.xw-action`, with
`data-function` and `data-value`, the value as JSON). When it's clicked,
the page calls `session.call(path, function, value)`: the same script's
function, with the value as its arguments (nothing, the value itself for one
parameter, or an array or object for more). A widget can list what it found
and let each item act on it:

```rust
fn web_widget(search: Search) -> web::Node {
    web::list([web::action("0x820", "show", 0x820)])
}

fn show(offset: i64) {
    web::emit("goto", #{"offset": offset});
}
```

### Showing `web::` output

`html` holds HTML fragments built from the script's values; text is
escaped, except what a script passes to `web::raw`. The fragments use
`xw-*` classes (`xw-card`, `xw-table`, `xw-hexdump`, …) that you style.
Since a script can still emit arbitrary markup through `web::raw`, render
it in a sandboxed frame rather than your page:

```js
const frame = document.createElement('iframe');
frame.sandbox = 'allow-scripts'; // no allow-same-origin: it can't reach your page
frame.srcdoc = `<!doctype html><style>${css}</style>${out.html.join('')}`;
document.body.append(frame);
```

`web::download(path)` renders `<a class="xw-download" data-path="<path>">`;
to offer the file, listen for clicks on those in the frame, `postMessage`
the path to your page, and serve `session.get(path)` as a Blob.

### Running off the main thread

`run` is synchronous, and a script can loop forever. Run sessions in a Web
Worker, and terminate the worker when a run takes too long; start a new one
(and `put` the files back) to carry on.

```js
// worker.js
import init, { XurSession } from './pkg/xur.js';

const ready = init();
let session;
onmessage = async ({ data }) => {
	await ready;
	session ??= new XurSession();
	for (const [path, bytes] of data.files) session.put(path, bytes);
	postMessage(session.run(data.entry));
};
```

```js
// page
const worker = new Worker(new URL('./worker.js', import.meta.url), { type: 'module' });
const timer = setTimeout(() => worker.terminate(), 5000);
worker.onmessage = ({ data: out }) => {
	clearTimeout(timer);
	console.log(out.stdout);
};
worker.postMessage({ entry: '/main.xur', files: [['/main.xur', enc.encode(src)]] });
```

### In Node

Build with `--target web` as above and initialise from the bytes:

```js
import { readFileSync } from 'node:fs';
import { initSync, XurSession } from './pkg/xur.js';

initSync({ module: readFileSync(new URL('./pkg/xur_bg.wasm', import.meta.url)) });
const session = new XurSession();
```
