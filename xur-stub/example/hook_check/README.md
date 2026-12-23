# Hook check

Scripts that hook real functions and report, case by case, whether each kind
of hook did what it should. One script needs no game; the other three each
check one managed runtime inside a real game.

| Script | Runtime | Host |
| --- | --- | --- |
| `native.xur` | none (libc functions) | any program that stays up a few seconds |
| `sts2.xur` | CoreCLR (.NET 9, Godot) | Slay the Spire 2, native Linux |
| `ror2.xur` | Mono (Unity) | Risk of Rain 2, Windows build under Proton |
| `megabonk.xur` | IL2CPP (Unity) | Megabonk, native Linux |

`report.xur` is the reporter all four share, and `panel.xur` the status panel
the three game scripts draw on the game's overlay.

## Reading the result

Every case reports once:

```
PASS <case>
FAIL <case>: <what went wrong>
SKIP <case>: <why it can't run here>
WAIT <case>: <what you have to do in the game>
RUN <case>
```

`RUN` is logged when the script starts a case it drives itself: if the game
freezes or dies, the last `RUN` line names the case it was in.

A hook is logged once it is in place, with what it is on:

```
HOOK <case>: <function> at <address> installed, is_frameless <true or false>
```

`is_frameless` says whether an exception can cross the hook (an IL2CPP method
hook gives no handle to ask). A case with no `HOOK` line never got its hook:
its `FAIL` line, or `/tmp/xur-stub.log`, says why.

What a script waits for before its cases (the game's runtime, its data, its
main thread) is logged every ten seconds with what is still missing, and
given up on after a few minutes:

```
still waiting for the game's IL2CPP runtime: <why it isn't there yet>
```

Every ten seconds the script logs where things stand and what it still waits
for, with the state of the hooks behind the cases you trigger, and once every
case has reported it ends with

```
hook_check <game>: N passed, M failed, K skipped
```

A run is good when that line says `0 failed`. A `SKIP` names a case the
runtime has no equivalent of, or one that is not safe to run.

Each script appends to its own log, `/tmp/hook-check-<game>.log`, and starts
every run with a line giving the time and the process id:

```
==== hook_check sts2: run started 2026-12-02T09:30:00+13:00 pid 1234 ====
```

The same lines go to the game's standard error. The stub's own log,
`/tmp/xur-stub.log`, is shared by everything the stub is loaded into and is
emptied each time it loads: it holds compile errors, errors a hook callback
raised, and the crash report if the game died. Read it before starting
anything else with the stub. Some cases make an error on purpose, and a line
`[hook_check] <case>: expected, and provoked by the case, are the errors
that follow: ...` comes before it.

If the log stops after a `10_throw_...: calling a hooked method that throws`
line, that case ended the game. Set `HOOK_CHECK_NO_THROW=1` beside
`XUR_STUB_PATH` and run again: the throw cases are skipped and the others
report.

## The status panel

The game scripts also show their status in the game, in a small window pinned
to the top-left corner and titled `hook_check <game>`:

- a first line with the counts (`N passed  M failed  K skipped  W waiting`),
  the seconds since the script started, and a spinner with a frame counter.
  The counter moves with every frame the script draws: if it stands still
  while the game still renders, the script is stuck;
- one row per case: yellow `WAIT` with what to do in the game, blue
  `RUNNING` for the case the script is in right now, green `PASS`, red `FAIL`
  with what went wrong, grey `SKIP` with the reason;
- the log's path, and a green `DONE` once every case has reported.

The panel draws what the log lines are made from and nothing else, and the
log remains the record: read the result there. About a minute after start the
log says once whether the panel is up:

```
overlay: drawing the status panel
overlay: unavailable (<reason>)
```

Without the overlay the checks run as before, with the log alone. Set
`HOOK_CHECK_NO_OVERLAY=1` beside `XUR_STUB_PATH` to leave the overlay's
render hooks out of a run. `sts2.xur` and `ror2.xur` draw through
`std::stub::overlay::egui` (the OpenGL/Vulkan present hook), `megabonk.xur`
through `std::stub::il2cpp::unity::egui` (drawn by Unity). The scripts need a
stub built with the default features, which include both.

No script writes to a save. Every hook passes its call through, or changes
the result of a pure helper for the script's own call only.

## native.xur

```sh
cargo build -p xur-stub
XUR_STUB_PATH=/path/to/xur/xur-stub/example/hook_check/native.xur \
    LD_PRELOAD=/path/to/xur/target/debug/libxur_stub.so sleep 5
```

Nothing to do: all sixteen cases run by themselves in under a second. The host
only has to outlive the script, which runs on a thread of the stub's. `cargo test -p xur-stub --test hook_check_native`
runs the same thing.

## sts2.xur (CoreCLR)

Steam > Slay the Spire 2 > Properties > Launch options:

```sh
XUR_STUB_PATH=/path/to/xur/xur-stub/example/hook_check/sts2.xur LD_PRELOAD=/path/to/xur/target/debug/libxur_stub.so %command%
```

Log: `/tmp/hook-check-sts2.log`.

1. Start the game and wait at the main menu. About ten seconds after the
   menu appears the script runs the cases that drive themselves (01, 03, 04,
   05_struct_by_value, 06 to 09, the 10_throw cases, 11 to 16); 03 takes
   five seconds more.
2. Hover or click a menu button, for a UI sound: `02_float_argument`.
3. Start a run (a new one, or continue) and play an attack card on an enemy:
   `05_stack_arguments`.

## ror2.xur (Mono)

Risk of Rain 2 is a Windows game, so the stub is the Windows build, loaded by
a proxy DLL in the game's folder:

```sh
cargo build -p xur-stub --target x86_64-pc-windows-gnu
# copy target/x86_64-pc-windows-gnu/debug/xur_stub.dll into the game's folder
```

The proxy is a stand-in for a DLL the game loads, such as `winhttp.dll`, made
once with `xur stub generate-proxy` (see "Proxy loading" in the repository's
README) and left in the game's folder beside `xur_stub.dll`. A folder that
already has one only needs the new `xur_stub.dll`.

Steam > Risk of Rain 2 > Properties > Launch options (the script's path as
Wine sees it, on the `Z:` drive):

```
WINEDLLOVERRIDES="winhttp=n,b" XUR_STUB_PATH=Z:\path\to\xur\xur-stub\example\hook_check\ror2.xur %command%
```

Log: `/tmp/hook-check-ror2.log`, on the drive the game runs from as Wine maps
it.

1. Start the game and wait at the main menu: 01, 03, 04, 06, 07, 08, 11, 13,
   14, 16 and the 10_throw cases run by themselves.
2. Start a run: `05_struct_by_value` (the camera asks for the shake at its
   position every frame).
3. Lose some health and wait for it to regenerate, or pick up a healing
   item: `02_float_argument`.

## megabonk.xur (IL2CPP)

Steam > Megabonk > Properties > Launch options:

```sh
XUR_STUB_PATH=/path/to/xur/xur-stub/example/hook_check/megabonk.xur LD_PRELOAD=/path/to/xur/target/debug/libxur_stub.so %command%
```

Log: `/tmp/hook-check-megabonk.log`.

1. Start the game and wait at the main menu: 15 runs first, then 01, 02, 03,
   04, 06, 07, 08, 10 and 11, all on Unity's main thread. If 15 fails,
   nothing runs that thread's queue, and every other case fails for it.
2. Start a run and jump: `05_struct_by_value` and `05_stack_arguments`.

## The cases

| Case | What it checks |
| --- | --- |
| `01_instance_int_passthrough` | an instance method's `this` and integer argument are read, and the call goes on unchanged |
| `02_float_argument` | a `float` argument is read as an `f32` |
| `03_object_kept_past_hook` | an object a hook was called with is still the same object five seconds and two collections later |
| `04_return_override_restored` | `Some(v)` replaces the return value, and the method is itself again afterwards |
| `05_struct_by_value` | a struct argument (a decimal, a `Vector3`) is read by value |
| `05_stack_arguments` | arguments past the registers are read, and the call goes on unchanged |
| `06_argument_rewrite` | a hook changes an argument and the original runs with it |
| `07_call_original_in_hook` | a hook calls the original itself and changes its result |
| `08_static_method` | a static method is hooked |
| `09_declared_object_hook` | (CoreCLR) a hook made with `hooking::create_as` on the compiled code gets a managed object |
| `10_throw_through_register_hook`, `10_throw_through_declared_hook` | the hooked method throws, the exception reaches the caller that catches it, and the game keeps running |
| `10_throw_through_stack_hook` | the same for a library method with an argument on the stack (`String.Compare`, `String.CompareOrdinal`), whose hook reads the stack and still resumes the method |
| `14_call_object` | (StS2, RoR2) a callback that takes the `hooking::Call`: replaces an argument with `set_arg`, runs the original with `call.original(..)`, and the same original throwing inside the callback reaches the method's caller as its exception |
| `16_original_throws_once` | (StS2, RoR2) a callback runs an original that throws, once, and sees the exception as a value: `Some(v)` answers in its place, `None` lets the caller catch it |
| `13_try_call` | (StS2, RoR2) a library method that throws, called with `try_call`: the script gets `Error::Managed` with the exception's type |
| `12_method_hook_removed` | (StS2) a method hook's handle: `remove()` takes the hook off the method, `apply()` puts it back |
| `11_call_object_kept` | a hook's call object used after its hook returned still gives its arguments, and raises for what needs the call to be going on |
| `15_main_thread_dispatch` | (StS2, Megabonk) a closure given to `dispatch` runs, on the game's main thread; fails if nothing has run it in time |

Which method of the game each case hooks is listed at the top of its script.
