# Architecture

This is how a `.xur` file goes from source code to running: the stages,
and the crates that implement them.

```text
                  xur-parser                 xur-resolve          xur-bytecode       xur-vm
               ┌──────────────┐        ┌────────────────────┐   ┌─────────────┐   ┌──────────┐
 greet.xur ──▶ │ lexer→parser │ ─AST─▶ │ load modules,      │ ─▶│ lower to    │ ─▶│ interpret│ ─▶ output
               └──────────────┘        │ resolve every name │   │ bytecode    │   │ bytecode │
                                       └────────────────────┘   └─────────────┘   └──────────┘
                     ▲                          ▲                                       ▲
              xur-span, xur-errors        native modules (xur-std) via xur-runtime ─────┘
```

We follow this program through every stage; each listing is the real
output of the `xur debug` command that shows it.

```rust
fn greet(name: str) -> str {
    "Hello, " + name
}

fn main() {
    let names = ["Ada", "Grace"];
    for name in names {
        std::io::println("{}", greet(name));
    }
}
```

## 0. Source files and spans (`xur-span`)

Every loaded file is added to a `SourceMap`, which lays files out one after
another in a single space of byte positions. A `Span` is just a byte range
in that space, so it identifies its file as well as its location, and
line/column positions are only computed when a message needs them.

Names are interned: a `Symbol` is a small index into a global table of
strings, so names are `Copy` and cheap to compare. An `Ident` is a symbol
with the span it was written at.

## 1. Lexing (`xur-parser::lexer`)

The lexer turns text into tokens that borrow from the source:

```console
$ xur debug tokens greet.xur
1:1      fn         fn
1:4      <ident>    greet
1:9      (          (
1:10     <ident>    name
1:14     :          :
1:16     <ident>    str
1:19     )          )
1:21     ->         ->
1:24     <ident>    str
1:28     {          {
2:5      <string>   "Hello, "
2:15     +          +
2:17     <ident>    name
3:1      }          }
...
```

It never stops at an error: an unknown character is reported and skipped,
an unterminated string still becomes a string. Literals keep their source
text; turning them into values (and reporting overflow or bad escapes) is
the parser's job.

## 2. Parsing (`xur-parser::parser`, `xur-ast`)

A recursive-descent parser builds the abstract syntax tree. Expressions are
parsed by precedence climbing over an operator table. Errors name what
was expected (`expected one of ``,`` or ``)``, found ``;```), and the parser
recovers at statement and item boundaries so one mistake doesn't hide the
rest. Nesting is limited (128 levels, chains of 1024 operators), so hostile
input is an error rather than a stack overflow. The syntax itself is
described in `xur.lang(7)`.

Every node pairs a `kind` with its span. Nodes that define or use names
get a `NodeId`, so later stages can record facts about them in side tables
instead of mutating the tree:

```console
$ xur debug ast greet.xur
Module {
    attrs: [],
    items: [
        Item {
            id: #8,
            attrs: [],
            vis: Inherited,
            kind: Fn(
                Fn {
                    ident: "greet"@3..8,
                    ...
                    decl: FnDecl {
                        inputs: [
                            Param {
                                pat: Pat {
                                    id: #1,
                                    kind: Ident(
                                        "name"@9..13,
                                    ),
                                    ...
                    body: Block {
                        stmts: [
                            Stmt {
                                kind: Expr(
                                    Expr {
                                        kind: Binary(
                                            BinOp {
                                                kind: Add,
                                            ...
```

The tree stays close to the source; the parser rewrites only `if let`
into a `match`, folds a `-` into the number literal it stands before, and
types a `self` parameter as `Self`.

Each parsed module is owned by its `LoadedModule` behind an `Arc`, and
freed with the program. Later stages borrow the trees from the program,
or, like the `ItemIndex`, hold the `Arc`s to keep what they point into
alive.

## 3. Loading and name resolution (`xur-resolve`)

A `Program` starts from the root file. The loader finds every
`std::import("path")` with a literal path and every `use` that names a
script file, and loads those files too (each once, so cycles are fine).
Together with the prelude, written in Xur, they form the program's modules.

A `use` names a script file when its path starts with `::`, `self::` or
`super::`; the parser records which in the tree's `UseBase`.
`use_path::locate` is the one rule that turns such a path into a file:
start at the project root (`Program::project_root`: the root file's
directory unless the host gave another in `LoadOptions`), the importing
file's directory or a parent of it; at each segment take `segment.xur` if
it is a file, else enter the directory `segment`; a directory on its own is
its `lib.xur`. The file is loaded under the same normalised path a
`std::import` of it uses, so both give one module, and the segments after
the file are left for name resolution. `LoadedModule::uses` records the
module and how many segments named it; a path that names no file is
reported on the segment the search stopped at.

Before names are resolved, **macros are expanded**: an item carrying an
attribute that a native module registered an expander for is handed to
it, and the xur source the expander returns is parsed and added to the
item's module. Each module is expanded once, when it is loaded.

An attribute's syntax is read in one place, `NormalizedAttr`, which keeps
names of several segments, typed literals, plain literals and nested
lists. What a registered native attribute is parsed from (`AttrInput`),
what a macro is given (`MacroArguments`) and what the language's own
attributes say (`BuiltinAttrs`, asked through `ItemIndex::builtin_attrs`
for `#[repr]`, `#[decorate]`, `#[try]` and `#[coerce]`) are all derived
from it.

Resolution then works out what every name refers to, in phases:

1. **Native modules** like `std` are declared from descriptions given by
   the runtime's registry (see below). Lazy ones stay empty until a path
   looks inside them.
2. **Items** of every module are declared in its scope, with separate type
   and value namespaces. Each definition gets a `DefId`. The integer
   values of `#[repr(..)]` enum variants are worked out here, and
   registered attributes are parsed and checked against what they are on.
3. **`use` declarations** are resolved, repeatedly until no more make
   progress, since one import may depend on another. A `use` of a script
   file starts at that file's module instead of a name in scope; with no
   further segments it binds the module itself. The name bound is the
   `as` rename if there is one. What each segment of a `use` path names is
   kept (`Resolutions::use_segment_res`) for editors.
4. **`impl` blocks** add their functions to their type's scope.
5. **Enum built-ins** (`from_str`, `len`, `values`) are added to each enum
   that doesn't define them, once per enum.
6. **Bodies**: every path and pattern inside items is resolved against a
   stack of local scopes ("ribs") and then the module. A name in a
   parameter, a `let` or a `for` always binds a new variable; in a `match`
   arm or an `is` pattern it may instead name a constant or unit variant.

The result maps `NodeId`s to what they mean:

```console
$ xur debug resolve greet.xur
greet.xur:1:10         name                         new local
greet.xur:1:16         str                          builtin type str
greet.xur:1:24         str                          builtin type str
greet.xur:2:17         name                         local name at greet.xur:1:10
greet.xur:6:9          names                        new local
greet.xur:7:9          name                         new local
greet.xur:7:17         names                        local names at greet.xur:6:9
greet.xur:8:9          std::io::println             native function std::io::println
greet.xur:8:32         greet                        function greet
greet.xur:8:38         name                         local name at greet.xur:7:9
```

Only names resolve statically. Members reached through a value, like
`math.add` on a module value or `point.x`, are looked up when the program
runs. A program can keep growing while it runs: `Program::import` loads and
resolves new modules (a `std::import` of a computed path) without
invalidating any existing `DefId` or `NodeId`. The errors of a module are
remembered with it, so importing a broken module fails every time. Files
and directories are found through the program's `FileLoader`, never the
disk directly, so a program loads the same from memory or a browser.

### Type inference (`xur-types`)

Running a program needs no static types. For the language server and
`xur check`, `xur-types` infers one for every expression and pattern from
the resolved program, and reports a value that cannot be of the type
written where it arrives. What cannot be known is `_`, which agrees with
everything.

## 4. Lowering to bytecode (`xur-bytecode`)

Functions are lowered the first time they are called. Each becomes a
control-flow graph of basic blocks over virtual registers; each block ends
in a terminator (`goto`, `branch`, `return`, `next` for loops):

```console
$ xur debug bytecode greet.xur
fn greet (captures: 0, params: 1, registers: 3)
  bb0:
    check r0: str
    r1 = "Hello, "
    r2 = r1 + r0
    check r2: str
    return r2

fn main (captures: 0, params: 0, registers: 13)
  bb0:
    r0 = "Ada"
    r1 = "Grace"
    r3 = [r0, r1]
    r4 = iter r3
    goto bb1
  bb1:
    r5 = next r4 ? bb2 : bb3
  bb2:
    r7 = native #6
    r8 = "{}"
    r9 = call greet(r5)
    r10 = call r7(r8, r9)
    goto bb1
  bb3:
    r12 = ()
    return r12

```

Lowering makes everything explicit:

- **Patterns** become test-and-branch sequences that bind registers.
- **`if`, `match`, loops, `&&`, `||` and `?`** become blocks and branches.
- **Closures** become separate functions whose first registers hold the
  values they captured.
- **Written types become `check` instructions.** Xur is checked at runtime
  where a type is written (`name: str` above); unwritten and generic types
  are never checked.

Lowering computes each expression into a fresh register and copies it into
the variable it is assigned to, and gives every statement a `()` result.
Before the code is cached, `fold_copies` tidies that up: a result copied
into a variable by the next instruction is written there directly
(`r18 = r16 % r17; r7 = r18` becomes `r7 = r16 % r17`), and constants
nothing reads are deleted, which is why the listing above has gaps in its
register numbers. The copy in front of an `as` coercion stays, because it
marks where the cast happens. `xur debug bytecode` shows the folded code.

`extract_loops` cuts the loops around a block out of a function and makes
each a function of its own. Its captures are the variables the loop uses, and
it returns which of the loop's exits it left by. That is how a loop is
compiled while it is running (see below).

The registers hold dynamically typed values, but the shape of the code (a
CFG of blocks over virtual registers) is Cranelift's, so a JIT can compile
the same bytecode the interpreter runs. `xur-jit` does: it compiles a
**kernel** of the bytecode and leaves the rest to the interpreter. The
kernel is a two-tier design. Native scalars (`i8`..`u64`/`usize`,
`f32`/`f64`, `bool`) compile to real Cranelift IR — arithmetic, comparisons,
bitwise ops and `as` casts become machine instructions. Everything heap-shaped
stays an opaque cell: field/index/method access, collection and closure
building, collection and integer-range loops, pattern matching, ADT and record
construction, and the `?` operator all marshal their operands and call back
into the VM through a fixed runtime-helper ABI. A function that calls a
compilable function calls it directly (no VM re-entry); a call to anything
else, and any instruction outside the kernel, falls back to the interpreter.
Register types are inferred by a small fixpoint so the compiled code knows
which registers are native and which are cells.

Compiled code is entered at its start, so a loop that is already running can't
change over to its function's. When one gets hot, the VM takes the loop out
with `extract_loops`, compiles it like a closure's body for the types the
frame's registers hold, and runs it on copies of them. It returns the number of
the exit it left by; the VM puts the changed registers back and interprets on
from there:

```text
fn main                              main::loop#0  (captures: i, sum)
  bb0: i = 0; sum = 0; goto bb1        bb0: n = 5000000; goto bb1
  bb1: branch i < n ? bb2 : bb3        bb1: branch i < n ? bb2 : bb3
  bb2: ...; goto bb1                   bb2: ...; goto bb1
  bb3: println(sum)                    bb3: return 0   (go on at `main`'s bb3)
```

The outermost loop is tried first, entered at whatever block is running, and
the ones inside it only if it can't be compiled.

## 5. Running (`xur-vm`, `xur-runtime`)

The VM keeps what all threads share: the `Program` (behind a lock, since
imports extend it), the registry, the cache of lowered functions, constant
values and stdout. Each thread runs an interpreter over a function's
register file, block by block:

```console
$ xur run greet.xur
Hello, Ada
Hello, Grace
```

Values (`xur-runtime::Value`) carry what they are. Lists and native
objects are shared and mutable, everything else immutable, and all of them
are `Send + Sync` so threads can share them. A list also carries its
element type (`ListElem`): typed, untyped (its items differ), or not decided
yet. A literal decides it from its items as it's built, or is built as the
`[T]` written where it stands; an empty list, a list of integer literals,
and a list from native code decide it when first needed, from the first
list type written for them or their items. So checking a value against a
written `[T]` compares one type rather than every item, and `push`, `insert`,
`extend` and `xs[i] = v` check each new item (`Context::admit`). `value.method()` is dispatched
on the value: `impl` functions for Xur structs and enums, registered
methods for native objects and built-in values like lists, and members for
module values. Runtime errors point at the expression that failed.

## Native code (`xur-runtime`, `xur-std`)

Rust functions and types reach Xur through a `Registry`, using
[facet](https://facet.rs) reflection:

- Any `Fn(A, B, ...) -> R` whose types implement `Facet` can be
  registered. Arguments are converted from Xur values by walking the
  type's shape with facet's `Partial`, and results back with `Peek`.
- A registered `#[derive(Facet)]` type lives in Xur as the Rust value
  itself, so methods taking `&mut self` change it in place. This holds
  whether you register it for its methods (`ty::<T>()`), by its fields
  alone (`reflect_type::<T>(name)`), or with only its shape
  (`reflect_shape(name, shape)`, as the reflection walk does; `unsafe`, as
  a shape cannot show the type is `Send`) — one native representation
  either way, which scripts can also
  construct with a `{ .. }` literal and pattern-match. A type whose shape
  isn't `Clone` falls back to a materialized record.
- Functions that need the running program (`std::import`, `thread::spawn`)
  take a `Context`, which the VM implements.
- The registry describes its modules to the resolver by name only, and
  lazy modules are only built when a program first uses them.

`std` (`xur-std`) is written entirely this way, as an ordinary client of
the registry: `io`, `fs`, `net`, `thread`, `sync`, `math`, `any`, `reflect`, `mem`, `re`, and
methods for lists, strings and numbers.

## Static types for tools (`xur-types`, `xur-lsp`)

Running a program needs no static types: a written type is checked when a
value arrives, and an unwritten one is not checked at all. Tools still want
to know types, so `xur-types` infers them from the resolved AST, off the
path to running.

`check_program` walks every function and constant body. Each expression is
checked against what its context expects, and inference variables, unified
as the body is walked, stand for what isn't written: an integer literal's
width, a generic function's type arguments at a call, a function's return
type when none is written (inferred from its body, on demand, with
recursion cut to `_`). Types keep their generic arguments, so `unwrap` on an
`Option<str>` returns `str`, and a closure passed where `fn(T) -> U` is
expected learns `T` from the receiver.

What the checker knows of native code it asks a `NativeSignatures`: the
signature of a function by id, and the fields and methods of a native
type. The answers are `NativeTy` descriptions, which the checker turns
into types at each call, with `T`/`K`/`V` bound to the receiver's elements
and names looked up in the function's module. So `xur-types` depends on
neither the runtime nor facet. The registry implements the trait
(`xur_runtime::signatures`) from what functions were registered with:
their `TypeDesc`s (typed for raw signatures too, unions included) and
return-type hints.

`Ty::Unknown` (shown `_`) agrees with every type, so what can't be known,
like a value read from JSON, never blocks inference elsewhere. The result,
`TypeckResults`, holds the type of every expression and pattern (`Expr`s
carry a `NodeId` for this), what each method call resolves to, and the
type errors.

### Checking

The checker reports only what the runtime is sure to fail on, so valid
dynamic code is never flagged:

- **Hints and requirements.** What a context expects of an expression is a
  hint: it guides inference (a closure's parameters, an integer's width)
  and is never an error. A *requirement* is a type the runtime checks: a
  parameter, a return type, an annotated `let`, a struct field written in a
  literal or assigned, a constant, an item added to a list. `require`
  compares the value's type with it deeply, allowing what the runtime
  converts: integer widths, float widths, records and structs, and for
  native functions integers as pointers and repr enums. A list's elements
  compare exactly, as the runtime compares a list's element type, and a
  list literal is typed as the runtime builds it, an untyped list's
  elements being `Ty::Untyped`. Type parameters are erased first, as the
  runtime doesn't check them.
- **Gradual locals.** A variable without a written type takes whatever it
  is assigned; one given values of different types is `_` from there on,
  and branches or list elements that disagree join to `_`. `Options {
  strict }` reports these instead.
- **Lookups and calls.** A method or field missing from a fully known type
  (a struct, a builtin, a native type, not `_`, a type parameter, a record
  or a map) is reported, following the VM's dispatch, with the closest
  name from the same member lists completions use. Argument counts come
  from the declaration for functions named by their path, and from the
  registration for natives (`Signature::required`, raw signatures'
  optional and rest parameters); a `#[decorate]`d function is whatever its
  decorator returns, so it's not counted.

`TypeckResults::diagnostics` turns the errors into `Diag`s, leaving out the
prelude's. `xur check` reports them as errors, `xur run --checked` as
warnings, and `xur-lsp` publishes them with the resolver's diagnostics.
The examples (`example/` and `xur-stub/example/`) are the false-positive
gate: tests require that they report nothing.

`xur-lsp` recomputes the results on each change and reads inlay hints,
hovers and `.` completions from them.

## Diagnostics (`xur-errors`)

Every stage reports problems as a `Diag`: a message, a primary span,
labelled spans and notes. A single emitter renders them as annotated source
snippets with ariadne, in whichever file of the source map they point.
