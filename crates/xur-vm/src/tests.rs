use std::io::{self, Write};
use std::path::Path;
use std::sync::{Arc, Mutex};

use xur_resolve::Program;
use xur_span::{MemoryFileLoader, RealFileLoader};

use crate::Vm;

mod assign_ops;
mod attribute_paths;
mod attribute_sites;
mod bindings;
mod builtin_type_names;
mod callbacks;
mod compiled_calls;
mod cycles;
mod error_kinds;
mod imports;
mod int_literals;
mod operand_order;
mod poisoned_locks;
mod range_loops;
mod repr_casts;
mod string_concat;
mod try_operator;
mod tuple_ctors;
mod typed_lets;
mod typed_lists;
mod use_files;
mod vm_options;

/// Captures what a program prints.
#[derive(Clone, Default)]
struct Output(Arc<Mutex<Vec<u8>>>);

impl Write for Output {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        self.0.lock().unwrap().extend_from_slice(buf);
        Ok(buf.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

/// Runs the program made of `files` (the first is the root), returning
/// what it printed, or the runtime error.
fn run_files(files: &[(&str, &str)]) -> Result<String, String> {
    run_files_with(xur_std::registry(), files)
}

/// `run_files` over `registry`, for tests that register their own natives.
fn run_files_with(
    registry: xur_runtime::Registry,
    files: &[(&str, &str)],
) -> Result<String, String> {
    let registry = Arc::new(registry);
    let loader = MemoryFileLoader::new(files.iter().copied());
    let (program, diags) = Program::load(
        Path::new(files[0].0),
        Box::new(loader),
        Box::new(Arc::clone(&registry)),
        Some(xur_std::PRELUDE),
    )
    .unwrap();
    let messages: Vec<_> = diags.iter().map(|d| d.message.as_str()).collect();
    assert!(diags.is_empty(), "{messages:?}");
    let output = Output::default();
    let vm = Vm::new(program, registry, Box::new(output.clone()));
    let result = vm.run_main();
    let printed = String::from_utf8(output.0.lock().unwrap().clone()).unwrap();
    result
        .map(|_| printed)
        .map_err(|error| error.into_message())
}

fn run(src: &str) -> Result<String, String> {
    run_files(&[("main.xur", src)])
}

/// A fresh VM over an empty root module, for driving the REPL engine
/// (`ingest`/`promote`/`eval_def`) line by line.
fn repl_vm() -> Vm {
    let registry = Arc::new(xur_std::registry());
    let loader = MemoryFileLoader::new([("<repl>", "")]);
    let (program, diags) = Program::load(
        Path::new("<repl>"),
        Box::new(loader),
        Box::new(Arc::clone(&registry)),
        Some(xur_std::PRELUDE),
    )
    .unwrap();
    assert!(diags.is_empty(), "{diags:?}");
    Vm::new(program, registry, Box::new(Output::default()))
}

#[test]
fn repl_engine_persists_shadows_and_isolates_errors() {
    let vm = repl_vm();

    // A binding, promoted so later lines see it unqualified.
    let (m1, d1) = vm.ingest("<repl:1>", "const x = 5;");
    assert!(d1.is_empty(), "{d1:?}");
    vm.promote(m1);

    // Reads the earlier binding from a *different* module (prelude promotion).
    let (m2, d2) = vm.ingest("<repl:2>", "const y = x + 1;");
    assert!(d2.is_empty(), "{d2:?}");
    vm.promote(m2);
    let y = vm.module_value(m2, "y").expect("y defined");
    assert_eq!(vm.display(&vm.eval_def(y).unwrap()), "6");

    // A function definition, then a call using the earlier binding.
    let (m3, d3) = vm.ingest("<repl:3>", "fn double(n: i64) -> i64 { n * 2 }");
    assert!(d3.is_empty(), "{d3:?}");
    vm.promote(m3);
    let (m4, d4) = vm.ingest("<repl:4>", "const dd = double(x);");
    assert!(d4.is_empty(), "{d4:?}");
    let dd = vm.module_value(m4, "dd").expect("dd defined");
    assert_eq!(vm.display(&vm.eval_def(dd).unwrap()), "10");

    // Shadowing: rebinding x overwrites it for later lines; cached `y` (=6) and
    // `dd` (=10) stay as they were because values don't recompute.
    let (m5, d5) = vm.ingest("<repl:5>", "const x = 9;");
    assert!(d5.is_empty(), "{d5:?}");
    vm.promote(m5);
    let (m6, d6) = vm.ingest("<repl:6>", "const z = x;");
    assert!(d6.is_empty(), "{d6:?}");
    let z = vm.module_value(m6, "z").expect("z defined");
    assert_eq!(vm.display(&vm.eval_def(z).unwrap()), "9");

    // A line with a resolve error is reported and leaves the session usable.
    let (_m7, d7) = vm.ingest("<repl:7>", "const bad = no_such_name;");
    assert!(
        !d7.is_empty(),
        "expected a resolve error for an undefined name"
    );
    let (m8, d8) = vm.ingest("<repl:8>", "const ok = x;");
    assert!(d8.is_empty(), "{d8:?}");
    let ok = vm.module_value(m8, "ok").expect("ok defined");
    assert_eq!(vm.display(&vm.eval_def(ok).unwrap()), "9");
}

#[test]
fn hello_world() {
    assert_eq!(
        run("fn main() { std::io::println(\"Hello, {}!\", \"World\"); }"),
        Ok("Hello, World!\n".into())
    );
}

#[test]
fn a_record_annotation_coerces_a_struct_and_back() {
    // `let r: record = struct` drops the nominal type into an untyped record;
    // `let s: Struct = record` coerces it back. `type_of` proves each step:
    // the struct is `Point`, the record is `record`, the result is `Point`.
    let src = "
        struct Point { x: i64, y: i64 }
        fn main() {
            let p = Point { x: 3, y: 4 };
            let r: record = p;
            std::io::println(\"{} {}\", r, std::any::type_of(r));
            let back: Point = r;
            std::io::println(\"{} {}\", back, std::any::type_of(back));
        }
    ";
    assert_eq!(
        run(src),
        Ok("{ x: 3, y: 4 } record\nPoint { x: 3, y: 4 } Point\n".into())
    );
}

#[test]
fn integers_take_the_type_of_their_position() {
    // An integer adopts the type of the variable, parameter, return, or `as` it
    // flows into — including the distinct `usize`/`isize`. (Unannotated literals
    // stay `i64`; see `the default literal type`.)
    let src = "
        fn param_ty(n: u8) -> type { std::any::type_of(n) }
        fn gives() -> usize { 42 }
        fn main() {
            let a: usize = 5;
            let b: isize = -3;
            let c = 9 as u16;
            std::io::println(\"{} {} {} {} {}\",
                std::any::type_of(a), std::any::type_of(b), std::any::type_of(c),
                std::any::type_of(gives()), param_ty(7));
        }
    ";
    assert_eq!(run(src), Ok("usize isize u16 usize u8\n".into()));
}

#[test]
fn the_default_literal_type_is_i64() {
    let src = "fn main() { std::io::println(\"{}\", std::any::type_of(5)); }";
    assert_eq!(run(src), Ok("i64\n".into()));
}

#[test]
fn an_out_of_range_integer_for_its_type_is_an_error() {
    let err = run("fn main() { let x: u8 = 300; }").unwrap_err();
    assert!(err.contains("expected `u8`"), "{err}");
}

#[test]
fn eprint_goes_to_the_redirected_stderr() {
    let src = "fn main() { std::io::println(\"out\"); std::io::eprintln(\"err {}\", 1); }";
    let registry = Arc::new(xur_std::registry());
    let (program, diags) = Program::load(
        Path::new("main.xur"),
        Box::new(MemoryFileLoader::new([("main.xur", src)])),
        Box::new(Arc::clone(&registry)),
        Some(xur_std::PRELUDE),
    )
    .unwrap();
    assert!(diags.is_empty());
    let (stdout, stderr) = (Output::default(), Output::default());
    let vm = Vm::new(program, registry, Box::new(stdout.clone()));
    vm.set_stderr(Box::new(stderr.clone()));
    vm.run_main().unwrap();
    assert_eq!(*stdout.0.lock().unwrap(), b"out\n");
    assert_eq!(*stderr.0.lock().unwrap(), b"err 1\n");
}

#[test]
fn arithmetic_control_flow_and_recursion() {
    let src = "
        fn fib(n: i64) -> i64 { if n < 2 { n } else { fib(n - 1) + fib(n - 2) } }
        fn main() {
            let parity = if 7 % 2 == 0 { \"even\" } else { \"odd\" };
            std::io::println(\"{} {} {}\", fib(15), parity, 1.5 * 2.0);
        }";
    assert_eq!(run(src), Ok("610 odd 3\n".into()));
}

#[test]
fn enums_impls_and_match() {
    let src = "
        enum Shape { Circle(f64) Rect(f64, f64) }
        impl Shape {
            fn area(self) -> f64 { match self { Shape::Circle(r) => 3.0 * r * r, Shape::Rect(w, h) => w * h } }
            fn square(side: f64) -> Self { Shape::Rect(side, side) }
        }
        fn main() {
            let shapes = [Shape::Circle(1.0), Shape::square(2.0)];
            for s in shapes { std::io::println(\"{} {}\", s, s.area()); }
        }";
    assert_eq!(run(src), Ok("Circle(1) 3\nRect(2, 2) 4\n".into()));
}

#[test]
fn if_let_binds_and_runs() {
    let src = "
        fn pick(n: i64) { if n > 0 { Some(n) } else { None } }
        fn main() {
            if let Some(x) = pick(5) { std::io::println(\"got {}\", x); }
            else { std::io::println(\"none\"); }
            if let Some(x) = pick(0) { std::io::println(\"got {}\", x); }
            else { std::io::println(\"none\"); }
            // no else: the body runs only on Some
            if let Some(x) = pick(7) { std::io::println(\"also {}\", x); }
        }";
    assert_eq!(run(src), Ok("got 5\nnone\nalso 7\n".into()));
}

#[test]
fn closures_capture_values() {
    let src = "
        fn apply(f: _, x: i64) -> i64 { f(x) }
        fn main() {
            let offset = 10;
            let shift = |x| { let y = x * 2; y + offset };
            std::io::println(\"{}\", apply(shift, 4));
        }";
    assert_eq!(run(src), Ok("18\n".into()));
}

#[test]
fn lists_are_shared_and_mutable() {
    let src = "
        fn main() {
            let xs = [1, 2, 3];
            let alias = xs;
            alias.push(4);
            xs[0] = 10;
            let total = 0;
            for x in xs { total = total + x; }
            std::io::println(\"{} {} {}\", xs, xs.len(), total);
        }";
    assert_eq!(run(src), Ok("[10, 2, 3, 4] 4 19\n".into()));
}

#[test]
fn results_and_the_try_operator() {
    let src = "
        fn half(n: i64) -> Result<i64, str> { if n % 2 == 0 { Ok(n / 2) } else { Err(\"odd\") } }
        fn quarter(n: i64) -> Result<i64, str> { let h = half(n)?; half(h) }
        fn main() {
            std::io::println(\"{} {}\", quarter(8), quarter(6));
            match \"12\".parse_int() { Ok(n) => std::io::println(\"{}\", n + 1), Err(e) => std::io::println(\"{}\", e) }
        }";
    assert_eq!(run(src), Ok("Ok(2) Err(\"odd\")\n13\n".into()));
}

#[test]
fn loops_break_and_continue() {
    let src = "
        fn main() {
            let found = loop { break 42; };
            let n = 0;
            while true { n = n + 1; if n < 5 { continue; } break; }
            std::io::println(\"{} {}\", found, n);
        }";
    assert_eq!(run(src), Ok("42 5\n".into()));
}

#[test]
fn modules_are_values_and_imports_can_be_dynamic() {
    let files = [
        (
            "main.xur",
            "const math = std::import(\"math.xur\");
             fn main() {
                 let name = \"math.xur\";
                 let modules = [math, std::import(name)];
                 for m in modules { std::io::println(\"{}\", m.add(2, 3)); }
                 std::io::println(\"{}\", math::add(1, 1));
             }",
        ),
        ("math.xur", "pub fn add(a: i64, b: i64) -> i64 { a + b }"),
    ];
    assert_eq!(run_files(&files), Ok("5\n5\n2\n".into()));
}

#[test]
fn type_names_follow_type_arguments() {
    let src = "
        struct Marker;
        fn name_of<T>() -> str { std::any::type_name::<T>() }
        fn main() { std::io::println(\"{} {}\", name_of::<Marker>(), name_of::<u32>()); }";
    assert_eq!(run(src), Ok("Marker u32\n".into()));
}

#[test]
fn runtime_errors() {
    assert_eq!(
        run("fn main() { 1 / 0; }"),
        Err("attempt to divide by zero".into())
    );
    assert_eq!(
        run("fn main() { 1 + 1.0; }"),
        Err("cannot apply `+` to integer and float".into())
    );
    assert_eq!(
        run("fn main() { [1].nope(); }"),
        Err("no method `nope` on `[i64]`".into())
    );
    assert_eq!(
        run("fn f() {}"),
        Err("the program has no `main` function".into())
    );
}

#[test]
fn the_examples_run() {
    let output = run_files(&[
        (
            "example/lang/main.xur",
            include_str!("../../../example/lang/main.xur"),
        ),
        (
            "example/lang/math.xur",
            include_str!("../../../example/lang/math.xur"),
        ),
    ]);
    insta_like(
        output,
        "Hello, World
1 + 0 = 1 (even)
1 + 1 = 2 (odd)
1 + 2 = 3 (even)
1 + 3 = 4 (odd)
1 + 4 = 5 (even)
1 + 5 = 6 (odd)
1 + 6 = 7 (even)
1 + 7 = 8 (odd)
1 + 8 = 9 (even)
1 + 9 = 10 (odd)
shift(4) = 18
cannot average zero items
2 + 3 = 5
2 + 3 = 5
area = 7
square area = 4
Struct name: ZeroPacked
CPacked: 16 bytes, 01000000000000000200000000000000
ZeroPacked: 8 bytes
Aligned: 104 bytes, c = 3
back again: Aligned { a: 1, b: 2, c: 3 }
",
    );
}

fn insta_like(actual: Result<String, String>, expected: &str) {
    match actual {
        Ok(actual) if actual == expected => {}
        other => panic!("expected:\n{expected}\nactual:\n{other:?}"),
    }
}

#[test]
fn option_and_result_methods_are_written_in_xur() {
    let src = "
        fn main() {
            let some = Some(2);
            let none: Option<i64> = None;
            std::io::println(\"{} {} {}\", some.is_some(), none.unwrap_or(7), some.map(|x| x * 10));
            let parsed = \"x\".parse_int();
            std::io::println(\"{} {}\", parsed.is_err(), parsed.ok());
        }";
    assert_eq!(run(src), Ok("true 7 Some(20)\ntrue None\n".into()));
}

#[test]
fn panics_stop_the_program() {
    assert_eq!(
        run("fn main() { let x: Option<i64> = None; x.unwrap(); }"),
        Err("called `unwrap` on `None`".into())
    );
    assert_eq!(
        run("fn main() { std::panic(\"bad {}\", 1); }"),
        Err("bad 1".into())
    );
}

#[test]
fn files() {
    let dir = std::env::temp_dir().join(format!("xur-fs-test-{}", std::process::id()));
    let dir = dir.display().to_string();
    let src = format!(
        "fn main() {{
            let dir = \"{dir}\";
            std::fs::create_dir_all(dir).unwrap();
            let path = dir + \"/notes.txt\";
            std::fs::write(path, \"one\\n\").unwrap();
            std::fs::append(path, \"two\\n\").unwrap();
            let file = std::fs::File::open(path).unwrap();
            std::io::println(\"{{}}\", file.read_to_string().unwrap().lines());
            std::io::println(\"{{}} {{}}\", std::fs::exists(path), std::fs::read_dir(dir).unwrap());
            std::fs::write_bytes(path, b\"\\x00\\xff\").unwrap();
            std::io::println(\"{{}}\", std::fs::read(path).unwrap());
            std::fs::remove(path).unwrap();
            std::io::println(\"{{}}\", std::fs::read_to_string(path).is_err());
        }}"
    );
    let output = run(&src);
    let _ = std::fs::remove_dir_all(&dir);
    assert_eq!(
        output,
        Ok("[\"one\", \"two\"]\ntrue [\"notes.txt\"]\nb\"\\x00\\xff\"\ntrue\n".into())
    );
}

#[test]
fn threads_and_channels() {
    let src = "
        fn main() {
            let (sender, receiver) = std::sync::channel();
            let workers = [];
            for i in 1..4 {
                workers.push(std::thread::spawn(|| {
                    sender.send(i * i).unwrap();
                    i
                }));
            }
            let joined = 0;
            for worker in workers { joined = joined + worker.join(); }
            let received = 0;
            for _ in 0..3 { received = received + receiver.recv().unwrap(); }
            std::io::println(\"{} {} {}\", joined, received, receiver.try_recv());
        }";
    assert_eq!(run(src), Ok("6 14 None\n".into()));
}

#[test]
fn errors_in_threads_reach_the_joiner() {
    let src = "fn main() { std::thread::spawn(|| 1 / 0).join(); }";
    assert_eq!(run(src), Err("attempt to divide by zero".into()));
}

#[test]
fn tcp_and_udp_sockets() {
    let src = "
        fn main() {
            let listener = std::net::TcpListener::bind(\"127.0.0.1:0\").unwrap();
            let address = listener.local_addr().unwrap();
            let server = std::thread::spawn(|| {
                let (client, _) = listener.accept().unwrap();
                let line = client.read_line().unwrap();
                client.write(\"echo: \" + line).unwrap();
            });
            let stream = std::net::TcpStream::connect(address).unwrap();
            stream.write(\"hi\\n\").unwrap();
            std::io::print(\"{}\", stream.read_line().unwrap());
            server.join();

            let a = std::net::UdpSocket::bind(\"127.0.0.1:0\").unwrap();
            let b = std::net::UdpSocket::bind(\"127.0.0.1:0\").unwrap();
            a.send_to(\"ping\", b.local_addr().unwrap()).unwrap();
            let (text, from) = b.recv_from(64).unwrap();
            std::io::println(\"{} {}\", text, from == a.local_addr().unwrap());
            std::io::println(\"{}\", std::net::TcpStream::connect(\"256.0.0.1:1\").is_err());
        }";
    assert_eq!(run(src), Ok("echo: hi\nping true\ntrue\n".into()));
}

#[cfg(unix)]
#[test]
fn unix_sockets() {
    let path = std::env::temp_dir().join(format!("xur-test-{}.sock", std::process::id()));
    let _ = std::fs::remove_file(&path);
    let src = format!(
        "fn main() {{
            let listener = std::net::UnixListener::bind(\"{}\").unwrap();
            let server = std::thread::spawn(|| {{ listener.accept().unwrap().write(\"over unix\\n\").unwrap(); }});
            let stream = std::net::UnixStream::connect(\"{}\").unwrap();
            std::io::print(\"{{}}\", stream.read_line().unwrap());
            server.join();
        }}",
        path.display(),
        path.display()
    );
    let output = run(&src);
    let _ = std::fs::remove_file(&path);
    assert_eq!(output, Ok("over unix\n".into()));
}

// A native generic type can be constructed by its freestanding builder or by an
// associated `Type::new`, with the turbofish on the type (`Cell::<T>::new`, the
// Rust spelling) or on the function (`Cell::new::<T>`). All three resolve, lower,
// and dispatch to the same native builder, and `set`/`get` round-trip — the
// end-to-end form of the `Field::<f32>::new` support mono-unity relies on.
#[test]
fn cell_associated_new_matches_the_freestanding_builder() {
    let src = "
        fn main() {
            let a = std::cell::new(1);
            let b = std::cell::Cell::<i64>::new(2);
            let c = std::cell::Cell::new::<i64>(3);
            b.set(b.get() + 20);
            std::io::println(\"{} {} {}\", a.get(), b.get(), c.get());
        }";
    assert_eq!(run(src), Ok("1 22 3\n".into()));
}

#[test]
fn the_channels_example_counts_primes() {
    let output = run_files(&[(
        "example/sync/channels.xur",
        include_str!("../../../example/sync/channels.xur"),
    )])
    .unwrap();
    let mut lines: Vec<_> = output.lines().collect();
    assert_eq!(lines.pop(), Some("1229 primes below 10000"));
    lines.sort();
    assert_eq!(
        lines,
        [
            "0..2500: 367 primes",
            "2500..5000: 302 primes",
            "5000..7500: 281 primes",
            "7500..10000: 279 primes"
        ]
    );
}

#[test]
fn the_echo_server_example_compiles() {
    // It serves forever, so only check that it loads without errors.
    let registry = Arc::new(xur_std::registry());
    let src = include_str!("../../../example/net/echo_server.xur");
    let loader = MemoryFileLoader::new([("example/net/echo_server.xur", src)]);
    let (_, diags) = Program::load(
        Path::new("example/net/echo_server.xur"),
        Box::new(loader),
        Box::new(registry),
        Some(xur_std::PRELUDE),
    )
    .unwrap();
    assert!(diags.is_empty(), "{diags:#?}");
}

#[test]
fn written_types_are_checked_at_runtime() {
    let check = |body: &str| run(&format!("struct Meters(f64);\nenum E {{ A }}\n{body}"));
    assert_eq!(
        check("fn f(x: u8) {} fn main() { f(300); }"),
        Err("expected `u8`, found 300".into())
    );
    assert_eq!(
        check("fn f(x: str) {} fn main() { f(1); }"),
        Err("expected `str`, found integer".into())
    );
    assert_eq!(
        check("fn main() { let m: Meters = E::A; }"),
        Err("expected `Meters`, found `E`".into())
    );
    assert_eq!(
        check("fn f() -> i64 { return \"no\"; } fn main() { f(); }"),
        Err("expected `i64`, found string".into())
    );
    assert_eq!(
        check("fn f(t: (i64, _)) {} fn main() { f((1, \"anything\")); f((1, 2, 3)); }"),
        Err("expected `(i64, _)`, found tuple".into())
    );
}

#[test]
fn unwritten_and_generic_types_are_not_checked() {
    let src = "fn id<T>(x: T) -> T { x }\nfn any(x: _) {}\nfn main() { id(1); id(\"a\"); any([]); let l = |x| x; l(1); }";
    assert_eq!(run(src), Ok(String::new()));
}

#[test]
fn bytes_are_shared_mutable_buffers() {
    let src = "
        fn main() {
            let header = b\"MZ\\x90\\x00\";
            let alias = header;
            alias[2] = 0x41;
            let typed: bytes = header + b\"!\";
            std::io::println(\"{} {} {} {}\", header, header[0], header[1..3], typed);
            for byte in b\"ab\" { std::io::print(\"{} \", byte); }
            std::io::println(\"{}\", b\"x\" == b\"x\");
        }";
    assert_eq!(
        run(src),
        Ok("b\"MZA\\x00\" 77 b\"ZA\" b\"MZA\\x00!\"\n97 98 true\n".into())
    );
    assert_eq!(
        run("fn main() { let b = b\"a\"; b[0] = 256; }"),
        Err("256 is not a byte (0 to 255)".into())
    );
}

#[test]
fn ranges_slice_lists_strings_and_tuples() {
    let src = "fn main() { std::io::println(\"{} {} {} {}\", [1, 2, 3, 4][1..], [1, 2, 3][..=1], \"héllo\"[1..3], (1, 2, 3)[1..]); }";
    assert_eq!(run(src), Ok("[2, 3, 4] [1, 2] él (2, 3)\n".into()));
    assert_eq!(
        run("fn main() { [1, 2][1..5]; }"),
        Err("range 1..5 is out of range for length 2".into())
    );
}

#[test]
fn bytes_methods() {
    let src = "
        fn main() {
            let data = std::bytes::zeroed(8);
            data.write_u32_le(0, 0xdeadbeef);
            data.write_i16_be(4, -2);
            std::io::println(\"{} {} {} {}\", data.to_hex(), data.read_u32_le(0).to_hex(), data.read_i16_be(4), data.read_u8(7));
            std::io::println(\"{} {}\", std::bytes::from_hex(\"4d5a\").unwrap(), \"hi\".to_bytes().decode());
            std::io::println(\"{}\", data.find(b\"\\xbe\\xad\"));
            std::io::println(\"{} {}\", [0x4d, 0x5a].to_hex(), \"4d 5a\".from_hex());
        }";
    assert_eq!(
        run(src),
        Ok(
            "efbeaddefffe0000 deadbeef -2 0\nb\"MZ\" Ok(\"hi\")\nSome(1)\nOk(\"4d5a\") Ok(b\"MZ\")\n"
                .into()
        )
    );
    assert_eq!(
        run("fn main() { b\"ab\".read_u32_le(0); }"),
        Err("4 byte(s) at offset 0 are out of range for 2 byte(s)".into())
    );
    assert_eq!(
        run("fn main() { std::bytes::zeroed(1).write_u8(0, 256); }"),
        Err("256 does not fit in `u8`".into())
    );
}

#[test]
fn the_bytes_example_runs() {
    let output = run_files(&[(
        "example/bytes/bytes.xur",
        include_str!("../../../example/bytes/bytes.xur"),
    )]);
    assert_eq!(
        output,
        Ok("00000000  58 55 52 21 01 00 03 00 ad de 00 00 ef be 00 00\n00000010  2a 00 00 00\nentries: Ok([57005, 48879, 1337])\nErr(\"not a XUR! file\")\nmagic at 1\n".into())
    );
}

#[test]
fn structs_have_named_fields() {
    let src = r#"
        struct Point { x: i64, y: i64 }
        enum Shape { Circle { r: f64 }, Rect { w: f64, h: f64 } }
        fn area(s: Shape) -> f64 {
            match s { Shape::Circle { r } => 3.0 * r * r, Shape::Rect { w, h: height } => w * height }
        }
        fn main() {
            let y = 2;
            let p = Point { y, x: 1 };
            let q = p;
            p.x = 10;
            let Point { x, .. } = p;
            std::io::println("{} {} {} {}", p, q.x, x, area(Shape::Rect { w: 2.0, h: 3.0 }));
        }
    "#;
    assert_eq!(run(src), Ok("Point { x: 10, y: 2 } 1 10 6\n".into()));
}

#[test]
fn nested_fields_are_assigned_through_copies() {
    let src = r#"
        struct Inner { n: i64 }
        struct Outer { inner: Inner, items: [i64] }
        fn main() {
            let o = Outer { inner: Inner { n: 1 }, items: [1] };
            o.inner.n = 5;
            o.items[0] = 7;
            std::io::println("{}", o);
        }
    "#;
    assert_eq!(
        run(src),
        Ok("Outer { inner: Inner { n: 5 }, items: [7] }\n".into())
    );
}

#[test]
fn struct_literal_errors() {
    let with = |body: &str| {
        run(&format!(
            "struct P {{ x: u8, y: u8 }} fn main() {{ {body} }}"
        ))
    };
    assert_eq!(with("P { x: 1 };"), Err("missing field(s) `y`".into()));
    assert_eq!(
        with("P { x: 1, y: 2, z: 3 };"),
        Err("no field `z` in this struct".into())
    );
    assert_eq!(
        with("P { x: 1, x: 2, y: 3 };"),
        Err("field `x` specified more than once".into())
    );
    assert_eq!(
        with("P { x: 300, y: 0 };"),
        Err("expected `u8`, found 300".into())
    );
    assert_eq!(
        with("let p = P { x: 1, y: 2 }; p.z;"),
        Err("no field `z` on `P`".into())
    );
    assert_eq!(
        with("let P { x } = P { x: 1, y: 2 };"),
        Err("pattern does not mention field(s) `y`".into())
    );
}

#[test]
fn the_structs_example_runs() {
    let output = run_files(&[(
        "example/lang/structs.xur",
        include_str!("../../../example/lang/structs.xur"),
    )]);
    assert_eq!(
        output,
        Ok(concat!(
            "Player { name: \"ada\", pos: Point { x: 0, y: 0 }, health: 100 }\n",
            "Moved { dx: 3, dy: -1 } -> ada at (3, -1), health 100\n",
            "Hit { damage: 30 } -> ada at (3, -1), health 70\n",
            "Moved { dx: 1, dy: 1 } -> ada at (4, 0), health 70\n",
            "start is still at Point { x: 0, y: 0 }\n",
        )
        .into())
    );
}

#[test]
fn reflection_lists_reads_and_calls() {
    let src = r#"
        use std::reflect;
        struct Point { x: i64, y: i64 }
        enum Shape { Circle(f64), Rect { w: f64, h: f64 } }
        impl Point {
            pub fn origin() -> Self { Point { x: 0, y: 0 } }
            pub fn sum(self) -> i64 { self.x + self.y }
            pub fn scaled(self, k: i64) -> Self { Point { x: self.x * k, y: self.y * k } }
        }
        fn main() {
            let p = Point { x: 1, y: 2 };
            let io = std::io;
            io::println("{} {} {}", reflect::type_name(p), reflect::fields(p), reflect::methods(p));
            io::println("{} {} {}", reflect::get(p, "y"), reflect::set(p, "x", 9), reflect::call(p, "scaled", [3]));
            io::println("{} {}", reflect::fields(Shape::Rect { w: 1.0, h: 2.0 }), reflect::type_name(Shape::Circle(1.0)));
            io::println("{} {} {}", reflect::fields((1, 2)), reflect::get((1, 2), "1"), reflect::has_method([1], "push"));
            io::println("{} {}", reflect::try_get(p, "z"), reflect::call("a,b", "split", [","]));
            let (sender, receiver) = std::sync::channel();
            io::println("{} {}", reflect::type_name(sender), reflect::methods(sender));
            reflect::call(sender, "send", [5]);
            io::println("{}", receiver.recv());
        }
    "#;
    assert_eq!(
        run(src),
        Ok(concat!(
            "Point [\"x\", \"y\"] [\"sum\", \"scaled\"]\n",
            "2 Point { x: 9, y: 2 } Point { x: 3, y: 6 }\n",
            "[\"w\", \"h\"] Shape::Circle\n",
            "[\"0\", \"1\"] 2 true\n",
            "None [\"a\", \"b\"]\n",
            "Sender [\"send\"]\n",
            "Some(5)\n",
        )
        .into())
    );
    assert_eq!(
        run("fn main() { std::reflect::call(1, \"nope\", []); }"),
        Err("no method `nope` on integer".into())
    );
}

#[test]
fn the_reflect_example_runs() {
    let output = run_files(&[(
        "example/reflect/reflect.xur",
        include_str!("../../../example/reflect/reflect.xur"),
    )]);
    assert_eq!(
        output,
        Ok(concat!(
            "robot: Robot\n  name = r2\n  pos: Pos\n    x = 0\n    y = 0\n  battery = 3\n",
            "commands: [\"forward\", \"right\", \"recharge\"]\n",
            "forward 2: now at (0, 2), battery 2\n",
            "right 1: now at (1, 2), battery 1\n",
            "jump 3: unknown command\n",
            "recharge: now at (1, 2), battery 100\n",
            "forward 5: now at (1, 7), battery 99\n",
            "\n--- function reflection ---\n",
            "Robot::forward:\n",
            "  params:      2\n",
            "  param_names: [\"self\", \"steps\"]\n",
            "  param_types: [Some(Robot), Some(i64)]\n",
            "  return_type: Some(Robot)\n",
        )
        .into())
    );
}

#[test]
fn layouts_follow_repr_and_field_attributes() {
    let src = r#"
        use std::reflect;
        #[repr(C)] struct C { a: u8, b: u64, c: u16 }
        #[repr(packed)] struct P { a: u8, b: u64, c: u16 }
        #[repr(align(32))] struct A { a: u8 }
        #[endian(Big)] struct B { a: u16, #[field(offset = 4)] b: i8 }
        struct N { inner: B, tail: u8 }
        fn main() -> Result<()> {
            let io = std::io;
            io::println("{}", reflect::layout::<C>());
            io::println("{}", reflect::layout::<P>());
            io::println("{}", reflect::layout::<A>());
            let b = reflect::layout::<B>();
            let data = b.to_bytes(B { a: 0x0102, b: -2 });
            io::println("{} {}", data.to_hex(), b.from_bytes(data)?);
            io::println("{}", reflect::layout_of(N { inner: B { a: 1, b: 1 }, tail: 0 }));
            Ok(())
        }
    "#;
    assert_eq!(
        run(src),
        Ok(concat!(
            "C (size 24, align 8) { a: u8 @ 0, b: u64 @ 8, c: u16 @ 16 }\n",
            "P (size 11, align 1) { a: u8 @ 0, b: u64 @ 1, c: u16 @ 9 }\n",
            "A (size 32, align 32) { a: u8 @ 0 }\n",
            "01020000fe00 B { a: 258, b: -2 }\n",
            "N (size 8, align 2) { inner: B @ 0, tail: u8 @ 6 }\n",
        )
        .into())
    );
}

#[test]
fn layout_errors() {
    let with =
        |items: &str, body: &str| run(&format!("use std::reflect; {items} fn main() {{ {body} }}"));
    assert_eq!(
        with(
            "struct S { a: u32, #[field(offset = 2)] b: u8 }",
            "reflect::layout::<S>();"
        ),
        Err("field `b` at offset 2 overlaps the field before it, which ends at 4".into())
    );
    assert_eq!(
        with("struct S { a: bytes }", "reflect::layout::<S>();"),
        Err("field `a`: `bytes` fields need a size: `#[field(size = n)]`".into())
    );
    assert_eq!(
        with("struct S { a: str }", "reflect::layout::<S>();"),
        Err("field `a`: `str` has no layout".into())
    );
    assert_eq!(
        with(
            "struct S { a: u8 }",
            "reflect::layout::<S>().to_bytes(S { a: 1 }); reflect::layout::<S>().write(b\"\", 0, S { a: 1 });"
        ),
        Err("`S` needs 1 byte(s) at offset 0, but there are only 0".into())
    );
    assert_eq!(
        with(
            "",
            "reflect::Layout::new(\"x\").field(\"a\", \"u8\").to_bytes((300,));"
        ),
        Err("no field `a` on tuple".into())
    );
    assert_eq!(
        with(
            "struct S { a: i64 }",
            "reflect::Layout::new(\"x\").field(\"a\", \"u8\").to_bytes(S { a: 300 });"
        ),
        Err("300 does not fit in field `a` (u8)".into())
    );
    assert_eq!(
        with("", "reflect::Layout::new(\"x\").field(\"a\", \"u3\");"),
        Err("`u3` is not a primitive type".into())
    );
}

#[test]
fn the_layout_example_runs() {
    let output = run_files(&[(
        "example/reflect/layout.xur",
        include_str!("../../../example/reflect/layout.xur"),
    )]);
    assert_eq!(output, Ok("Padded (size 8, align 4) { flag: u8 @ 0, value: u32 @ 4 }\nTagged (size 16, align 16) { tag: bytes[4] @ 0, value: u32 @ 8 }\n58555200000000000000cafe00000000\nBitmap (size 30, align 1) { file: FileHeader @ 0, info: InfoHeader @ 14 }\n38 bytes: 424d26000000000000001e000000100000000200000001000000010018000000ffff00000000\n2x1 pixels at offset 30\n  magic u16 at 0\n  size u32 at 2\n  reserved u32 at 6\n  pixels_at u32 at 10\nRecord (size 12, align 4) { id: u16 @ 0, score: f32 @ 4, alive: bool @ 8 }\n000000000000000000000000070000000000c03f01000000\n{ id: 7, score: 1.5, alive: true }\nLE layout: FileHeader (size 14, align 1) { magic: u16 @ 0, size: u32 @ 2, reserved: u32 @ 6, pixels_at: u32 @ 10 }\nBE layout: FileHeader (size 14, align 1) { magic: u16 @ 0, size: u32 @ 2, reserved: u32 @ 6, pixels_at: u32 @ 10 }\nLE bytes: 424d640000000000000036000000\nBE bytes: 4d42000000640000000000000036\nFrom BE: magic=19778, size=100, pixels_at=54\nBE bytes read as LE: magic=16973, size=1677721600\n".into()));
}

#[test]
fn reflection_names_variants() {
    let src = r#"
        enum Shape { Circle(f64), Square }
        struct Point { x: i64 }
        fn main() {
            let v = std::reflect::variant;
            std::io::println("{} {} {}", v(Shape::Circle(1.0)), v(Shape::Square), v(Point { x: 1 }));
        }
    "#;
    assert_eq!(
        run(src),
        Ok("Some(\"Circle\") Some(\"Square\") None\n".into())
    );
}

#[test]
fn structs_know_their_bytes() {
    let src = r#"
        use std::mem;
        #[endian(Big)]
        struct Header { magic: u16, #[field(offset = 4)] len: u32 }
        struct Own { a: u8 }
        impl Own { pub fn byte_size(self) -> str { "mine" } }
        enum Packet { Ping { id: u16 } }
        fn main() {
            let h = Header { magic: 0x4d5a, len: 3 };
            let io = std::io;
            io::println("{} {} {} {}", h.to_bytes().to_hex(), h.byte_size(), mem::size_of::<Header>(), mem::align_of::<Header>());
            io::println("{} {}", mem::from_bytes::<Header>(h.to_bytes()), mem::size_of_val(h));
            io::println("{} {}", Own { a: 1 }.byte_size(), Own { a: 1 }.to_bytes());
            io::println("{}", Packet::Ping { id: 1 }.to_bytes());
        }
    "#;
    assert_eq!(
        run(src),
        Ok(concat!(
            "4d5a000000000003 8 8 4\n",
            "Header { magic: 19802, len: 3 } 8\n",
            "mine b\"\\x01\"\n",
            "b\"\\x01\\x00\"\n",
        )
        .into())
    );
    assert_eq!(
        run("struct S { name: str } fn main() { S { name: \"x\" }.to_bytes(); }"),
        Err("field `name`: `str` has no layout".into())
    );
}

// Small, single-purpose `std::re` examples. The image ones build a PE in
// memory, so they are portable and deterministic; the proc ones read the
// current process, so they only run on the hosts the suite runs on.
fn re_image_example(file: &str, source: &str, expected: &str) {
    assert_eq!(run_files(&[(file, source)]), Ok(expected.into()));
}

#[test]
fn re_image_examples_run() {
    re_image_example(
        "example/re/image/build.xur",
        include_str!("../../../example/re/image/build.xur"),
        "built 1024 bytes, magic 5a4d\n",
    );
    re_image_example(
        "example/re/image/fields.xur",
        include_str!("../../../example/re/image/fields.xur"),
        "machine ImageFileMachine::Amd64\n",
    );
    re_image_example(
        "example/re/image/loaded.xur",
        include_str!("../../../example/re/image/loaded.xur"),
        "answer at 180002000: b82a000000c3\n",
    );
}

// Parse/load options: the reflected `ModuleLoadOptions` record gains chainable
// builder methods (dispatched on the record via `from_value`), passed to
// `parse_with`.
#[test]
fn re_dotnet_load_options_example_runs() {
    assert_eq!(
        run_files(&[(
            "example/re/dotnet/load_options.xur",
            include_str!("../../../example/re/dotnet/load_options.xur"),
        )]),
        Ok("parsed with options: Example.dll
  type: <Module>
"
        .into())
    );
}

// Portable PDB round-trip: emit a PE + standalone .pdb carrying a document and
// sequence points, read the pair back, and confirm the debug info survives.
#[test]
fn re_dotnet_pdb_example_round_trips() {
    assert_eq!(
        run_files(&[(
            "example/re/dotnet/pdb.xur",
            include_str!("../../../example/re/dotnet/pdb.xur"),
        )]),
        Ok("wrote a 1536 byte PE and a 252 byte Portable PDB

=== source mapping read back from the PDB ===
Main (document: Program.cs)
  instruction 0 -> line 5, cols 9-44
  instruction 2 -> line 6, cols 9-18
"
        .into())
    );
}

// The .NET IL interpreter: scalars, an object receiver, a byte array in and
// out, a file given and one read through a callback, and a static constructor.
#[test]
fn re_dotnet_vm_example_runs() {
    assert_eq!(
        run_files(&[(
            "example/re/dotnet/vm.xur",
            include_str!("../../../example/re/dotnet/vm.xur"),
        )]),
        Ok("is_interpretable: true
Answer() = 42
counter.GetValue() = 1337
Echo(de ad be ef) round-trips 4 bytes
Key() with key.bin given = 3 bytes
  it asked for key.bin
Key() through a reader = 1 bytes
Seeded: is_interpretable false, with statics true
Seeded() alone: could not fold a concrete value
Seeded() after the static constructor = Value::I32(7)
"
        .into())
    );
}

// Stepping through a run: a trace into a call, a changed value, a stop.
#[test]
fn re_dotnet_vm_debug_example_runs() {
    assert_eq!(
        run_files(&[(
            "example/re/dotnet/vm_debug.xur",
            include_str!("../../../example/re/dotnet/vm_debug.xur"),
        )]),
        Ok("Area(3, 4), step by step:
  IL_0 ldarg.0  stack []
  IL_1 ldarg.1  stack [Value::I32(3)]
  IL_2 mul  stack [Value::I32(3), Value::I32(4)]
  IL_3 stloc.0  stack [Value::I32(12)]
  IL_4 ldloc.0  stack []
  IL_5 ldc.i4.2  stack [Value::I32(12)]
  IL_6 call VmDebug.Shapes::Square  stack [Value::I32(12), Value::I32(2)]
    IL_0 ldarg.0  stack []
    IL_1 ldarg.0  stack [Value::I32(2)]
    IL_2 mul  stack [Value::I32(2), Value::I32(2)]
    IL_3 ret  stack [Value::I32(4)]
  IL_11 add  stack [Value::I32(12), Value::I32(4)]
  IL_12 ret  stack [Value::I32(16)]
= Value::I32(16)
with a = 100: Value::I32(104)
after 4 instructions: stopped by the debugger
"
        .into())
    );
}

// Bounds (step budget) and the missing-capability policy (Error vs Bail).
#[test]
fn re_dotnet_vm_limits_example_runs() {
    assert_eq!(
        run_files(&[(
            "example/re/dotnet/vm_limits.xur",
            include_str!("../../../example/re/dotnet/vm_limits.xur"),
        )]),
        Ok("Sum() with a generous budget = Value::I32(100)
Sum() with budget(50): exceeded the step budget
bounded run of Add(2, 3) = Value::I32(5)
OnMissing::Error: opcode `add` is not enabled in this VM
OnMissing::Bail: could not fold a concrete value
"
        .into())
    );
}

// The run report: unmodeled calls, a tripped limit, a disabled opcode.
#[test]
fn re_dotnet_vm_report_example_runs() {
    assert_eq!(
        run_files(&[(
            "example/re/dotnet/vm_report.xur",
            include_str!("../../../example/re/dotnet/vm_report.xur"),
        )]),
        Ok("Greet() folded to Some(Value::I32(7))
  but its report flags: [UnmodeledCall::WellKnown(WellKnownMethod::Console(ConsoleMethod::WriteLineStr))]
  (steps 4, stopped false)
  model next: System.Console::WriteLine
budget(1) tripped the step limit (after 2 steps)
the run stopped on a disabled `add`
Fail() threw System.InvalidOperationException: bad state
  warnings: [], not_modeled: None
body(7) = Value::I32(21)
  with budget(1): limit_hit Some(Limit::Steps)
"
        .into())
    );
}

// Environment providers: ProcessorCount and a manifest resource.
#[test]
fn re_dotnet_vm_providers_example_runs() {
    assert_eq!(
        run_files(&[(
            "example/re/dotnet/vm_providers.xur",
            include_str!("../../../example/re/dotnet/vm_providers.xur"),
        )]),
        Ok("Cores() with no provider = Some(Value::I32(1))
Cores() with processor_count(8) = Value::I32(8)
FirstResByte() with no provider = None
  the run asked for resource blob
FirstResByte() with resources = Value::I32(42)
"
        .into())
    );
}

// Script intrinsics: replace a BCL call, rewrite the built-in's answer, log and
// pass the rest through unchanged, and answer a static field.
#[test]
fn re_dotnet_vm_intrinsics_example_runs() {
    assert_eq!(
        run_files(&[(
            "example/re/dotnet/vm_intrinsics.xur",
            include_str!("../../../example/re/dotnet/vm_intrinsics.xur"),
        )]),
        Ok("built-in handler only:
  Cores()       = Some(Value::I32(1))
  Shout(\"hi\")   = Some(Value::Str(\"HI!\"))
  Answer()      = Some(Value::I32(42))
  Blank()       = Some(Value::Str(\"\"))

with the script's handler:
  Cores()       = Value::I32(8)
  [hook] System.String::ToUpper [Value::Str(\"hi\")] -> Some(Value::Str(\"HI\"))
  [hook] System.String::Concat [Value::Str(\"HI\"), Value::Str(\"!\")] -> Some(Value::Str(\"HI!\"))
  Shout(\"hi\")   = Value::Str(\"HI!\")
  Answer()      = Value::I32(4101)
  [hook] read System.String::Empty
  Blank()       = Value::Str(\"<empty>\")
"
        .into())
    );
}

// std::native calls real libc on Linux and self-skips elsewhere, so just assert
// it runs — enough to catch a binding/marshalling regression.
#[test]
fn native_call_libc_example_runs() {
    assert!(
        run_files(&[(
            "example/native/call_libc.xur",
            include_str!("../../../example/native/call_libc.xur"),
        )])
        .is_ok()
    );
}

// Obfuscation output is non-deterministic (random renames), so just assert the
// example runs — enough to catch hao-obf API drift (a new config field, say).
#[test]
fn re_dotnet_obf_example_runs() {
    assert!(
        run_files(&[(
            "example/re/dotnet/obf.xur",
            include_str!("../../../example/re/dotnet/obf.xur"),
        )])
        .is_ok()
    );
}

// Scoped protection (add_for + scope_matching): the predicate runs per method,
// so this catches a regression in the Scope/MethodInfo projection too.
#[test]
fn re_dotnet_obf_scope_example_runs() {
    assert!(
        run_files(&[(
            "example/re/dotnet/obf_scope.xur",
            include_str!("../../../example/re/dotnet/obf_scope.xur"),
        )])
        .is_ok()
    );
}

// Composing the pass set: all()/new(), remove(), and the InterleavedMba variant.
#[test]
fn re_dotnet_obf_passes_example_runs() {
    assert!(
        run_files(&[(
            "example/re/dotnet/obf_passes.xur",
            include_str!("../../../example/re/dotnet/obf_passes.xur"),
        )])
        .is_ok()
    );
}

// Stack heights, slot uses, macro forms and insert_after on an emitted body.
#[test]
fn re_dotnet_il_example_runs() {
    let out = run_files(&[(
        "example/re/dotnet/il.xur",
        include_str!("../../../example/re/dotnet/il.xur"),
    )])
    .unwrap();
    for line in [
        "  [1] stloc.0 SlotAccess::Store local 0\n",
        "  [0] ldloc.0 SlotAccess::Load local 0 (pure)\n",
        "simplified: stloc\noptimized:  stloc.0\n",
        "IL_000a: ldc.i4.0; IL_000b: pop; IL_000c: ldc.i4.7; IL_000d: stloc.0;",
    ] {
        assert!(out.contains(line), "missing {line:?} in {out}");
    }
}

// A body's control-flow graph, on the installed .NET's Enumerable.Count (the
// example says so and returns when there is no .NET install).
#[test]
fn re_dotnet_cfg_example_runs() {
    let out = run_files(&[(
        "example/re/dotnet/cfg.xur",
        include_str!("../../../example/re/dotnet/cfg.xur"),
    )])
    .unwrap();
    if out.starts_with("no .NET install") {
        return;
    }
    assert!(out.contains("CfgHandler::Finally"), "{out}");
    assert!(out.contains("loop: block"), "{out}");
}

// Raw tokens, IL offsets and member references followed to definitions.
#[test]
fn re_dotnet_tokens_example_runs() {
    let out = run_files(&[(
        "example/re/dotnet/tokens.xur",
        include_str!("../../../example/re/dotnet/tokens.xur"),
    )])
    .unwrap();
    assert!(out.starts_with(
        "IL_0002: call (token 0x06000001)\n  resolves to Twice with 4 instruction(s)\n  IL_0002 is instruction 1\n  IL_0003 starts no instruction: None\n0x06000099 names: None\n"
    ), "{out}");
}

// Deob pass selection, typed protectors, module passes, and rename_back.
#[test]
fn re_dotnet_deob_passes_example_runs() {
    let out = run_files(&[(
        "example/re/dotnet/deob_passes.xur",
        include_str!("../../../example/re/dotnet/deob_passes.xur"),
    )])
    .expect("deob_passes example runs");
    // The deob binding surfaces hao-deob's full engine pass list.
    assert!(out.contains(
        r#"engine passes: ["inline", "mba", "unflatten", "cflow", "cleanup", "prune-locals"]"#
    ));
    // rename_back restores both the type (`a` -> `App.Program`) and method.
    assert!(out.contains("renamed 2 symbol(s)"));
    assert!(out.contains("App.Program"));
}

#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
#[test]
fn re_proc_examples_run() {
    for (file, source) in [
        (
            "example/re/proc/modules.xur",
            include_str!("../../../example/re/proc/modules.xur"),
        ),
        (
            "example/re/proc/regions.xur",
            include_str!("../../../example/re/proc/regions.xur"),
        ),
        (
            "example/re/proc/read.xur",
            include_str!("../../../example/re/proc/read.xur"),
        ),
    ] {
        assert!(run_files(&[(file, source)]).is_ok(), "{file} failed");
    }
}

#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
#[test]
fn proc_inspects_the_current_process() {
    let src = r#"
        use std::re::proc;
        fn main() {
            let io = std::io;
            let handle = proc::open_current().unwrap();
            let modules = handle.modules().unwrap();
            io::println("{} {} {}", proc::current_pid() > 0, handle.pointer_width().unwrap(), modules.len() > 0);
            io::println("{} {}", handle.read(modules[0].base, 4).unwrap().len(), handle.is_alive());
            io::println("{}", proc::protection_names(7));
        }
    "#;
    assert_eq!(
        run(src),
        Ok("true 8 true\n4 true\n[\"READ\", \"WRITE\", \"EXECUTE\"]\n".into())
    );
}

#[test]
fn std_re_reports_bad_input() {
    assert_eq!(
        run("fn main() { std::io::println(\"{}\", std::re::AnyImage::load(b\"nope\").is_err()); }"),
        Ok("true\n".into())
    );
    assert_eq!(
        run("fn main() { std::re::pe::ImageDef::new_dll(\"Amd64\"); }"),
        Err("expected `ImageFileMachine`, found string".into())
    );
    assert_eq!(
        run("fn main() { std::io::println(\"{}\", std::re::pe::section_flags([\"NOPE\"])); }"),
        Ok("Err(\"no flag `NOPE`\")\n".into())
    );
}

#[test]
fn tuple_fields_are_read_and_assigned_by_number() {
    let src = r#"
        struct P { pair: (i64, (i64, i64)) }
        fn main() {
            let t = ((1, 2), (3, (4, 5)));
            let p = P { pair: (1, (2, 3)) };
            p.pair.1.0 = 20;
            t.0 = 9;
            std::io::println("{} {} {} {}", t.0, t.1.1.0, p, p.pair.1);
        }
    "#;
    assert_eq!(
        run(src),
        Ok("9 4 P { pair: (1, (20, 3)) } (20, 3)\n".into())
    );
    assert_eq!(
        run("fn main() { (1, 2).2; }"),
        Err("no field `2` on tuple".into())
    );
}

#[test]
fn rust_types_are_built_and_matched_like_xur_ones() {
    let src = r#"
        use std::re::{ExportLocation, pe::ImageFileMachine, pe::ImageDataDirectory};
        fn describe(m: ImageFileMachine) -> str {
            match m {
                ImageFileMachine::Amd64 => "x86-64",
                ImageFileMachine::Other(n) => "other " + n.to_hex(),
                _ => "something else",
            }
        }
        fn main() {
            let io = std::io;
            let dll = std::re::pe::ImageDef::new_dll(ImageFileMachine::Amd64);
            io::println("{} {}", dll.coff_header.machine == ImageFileMachine::Amd64, dll.coff_header.machine);
            io::println("{} {} {}", describe(ImageFileMachine::Amd64), describe(ImageFileMachine::Other(0x1234)), describe(ImageFileMachine::I386));
            let at = ExportLocation::Address(4096);
            match at {
                ExportLocation::Address(a) => io::println("{} {}", a, at.0),
                ExportLocation::Forwarder(name) => io::println("{}", name),
            }
            let dir = ImageDataDirectory { size: 16, virtual_address: 0x1000 };
            let ImageDataDirectory { virtual_address, .. } = dir;
            io::println("{} {} {}", dir, virtual_address, std::reflect::type_name(dir));
        }
    "#;
    assert_eq!(
        run(src),
        Ok(concat!(
            "true ImageFileMachine::Amd64\n",
            "x86-64 other 1234 something else\n",
            "4096 4096\n",
            "ImageDataDirectory { virtual_address: 4096, size: 16 } 4096 ImageDataDirectory\n",
        )
        .into())
    );
    let with = |body: &str| {
        run(&format!(
            "use std::re::{{ExportLocation, pe::ImageDataDirectory}}; fn main() {{ {body} }}"
        ))
    };
    assert_eq!(
        with("ExportLocation::Address(1, 2);"),
        Err("`ExportLocation::Address` takes 1 field(s), but 2 were given".into())
    );
    assert_eq!(
        with("ExportLocation::Address;"),
        Err("`ExportLocation::Address` takes 1 field(s), but 0 were given".into())
    );
    assert_eq!(
        with("ImageDataDirectory { size: 1 };"),
        Err("missing field `virtual_address` for `ImageDataDirectory`".into())
    );
    assert_eq!(
        with("ImageDataDirectory { size: 1, virtual_address: 2, extra: 3 };"),
        Err("`ImageDataDirectory` has no field `extra`".into())
    );
    assert_eq!(
        with("std::re::pe::ImageDef::new_dll(std::re::pe::ImageFileMachine::Other(-1));"),
        Err("-1 does not fit in `u16`".into())
    );
}

#[test]
fn any_image_gives_the_file_inside() {
    let src = r#"
        use std::re::{AnyImage, pe::{ImageDef, ImageFileMachine}};
        fn main() {
            let data = ImageDef::new_dll(ImageFileMachine::I386).write().unwrap();
            let image = AnyImage::load(data).unwrap();
            let pe = image.as_pe().unwrap();
            std::io::println("{} {}-bit {} {}", image.format(), if image.is_64() { 64 } else { 32 }, pe.coff_header.machine, image.as_elf());
        }
    "#;
    assert_eq!(
        run(src),
        Ok("pe 32-bit ImageFileMachine::I386 None\n".into())
    );
}

#[test]
fn main_may_return_a_result() {
    // `Ok` and plain values succeed with no output.
    assert_eq!(
        run("fn main() -> Result<i64, str> { Ok(7) }"),
        Ok(String::new())
    );
    assert_eq!(run("fn main() { 1 + 1; }"), Ok(String::new()));
    // `Err` from `main` fails the program, showing the error's value.
    let src = r#"
        fn bad() -> Result<i64, str> { Err("boom") }
        fn main() -> Result<(), str> {
            std::io::println("before");
            bad()?;
            std::io::println("after");
            Ok(())
        }
    "#;
    assert_eq!(run(src), Err("main returned an error: boom".into()));
}

#[test]
fn field_assignment_checks_the_declared_type() {
    let src = "struct P { x: u8, y: i64 } fn main() { let p = P { x: 1, y: 2 }; p.x = 5; p.y = p.x; std::io::println(\"{}\", p); }";
    assert_eq!(run(src), Ok("P { x: 5, y: 5 }\n".into()));
    let bad = "struct P { x: u8 } fn main() { let p = P { x: 1 }; p.x = 300; }";
    assert_eq!(run(bad), Err("expected `u8`, found 300".into()));
    // `reflect::set` goes through the same check.
    let reflect = "struct P { x: u8 } fn main() { std::reflect::set(P { x: 1 }, \"x\", 300); }";
    assert_eq!(run(reflect), Err("expected `u8`, found 300".into()));
    // An untyped or generic field is never checked.
    let loose = "struct P { x: _ } fn main() { let p = P { x: 1 }; p.x = \"now a string\"; std::io::println(\"{}\", p); }";
    assert_eq!(run(loose), Ok("P { x: \"now a string\" }\n".into()));
}

#[test]
fn struct_patterns_on_rust_types_must_name_every_field() {
    let whole = "use std::re::pe::ImageDataDirectory;
        fn main() {
            let d = ImageDataDirectory { virtual_address: 16, size: 8 };
            let io = std::io;
            match d { ImageDataDirectory { virtual_address, size } => io::println(\"{} {}\", virtual_address, size) }
            match d { ImageDataDirectory { virtual_address, .. } => io::println(\"{}\", virtual_address) }
            match d {
                ImageDataDirectory { virtual_address } => io::println(\"no\"),
                _ => io::println(\"needs all fields\"),
            }
        }";
    assert_eq!(run(whole), Ok("16 8\n16\nneeds all fields\n".into()));
    let dup = "use std::re::pe::ImageDataDirectory;
        fn main() { let d = ImageDataDirectory { virtual_address: 1, size: 2 }; match d { ImageDataDirectory { size: a, size: b } => 1 }; }";
    assert_eq!(run(dup), Err("field `size` bound more than once".into()));
}

#[test]
fn native_objects_without_display_show_their_type_name() {
    let src = "fn main() {
            let data = std::re::pe::ImageDef::new_dll(std::re::pe::ImageFileMachine::Amd64).write().unwrap();
            std::io::println(\"{}\", std::re::pe::PEFile::parse(data).unwrap());
        }";
    assert_eq!(run(src), Ok("<PEFile>\n".into()));
}

/// Runs `src`, returning the raw runtime error (with its notes), with
/// `?` tracing set to `tracing`.
fn run_for_error(src: &str, tracing: bool) -> crate::RuntimeError {
    let registry = Arc::new(xur_std::registry());
    let (program, diags) = Program::load(
        Path::new("main.xur"),
        Box::new(MemoryFileLoader::new([("main.xur", src)])),
        Box::new(Arc::clone(&registry)),
        Some(xur_std::PRELUDE),
    )
    .unwrap();
    assert!(diags.is_empty(), "{diags:?}");
    let vm = Vm::new(program, registry, Box::new(Output::default()));
    vm.set_tracing(tracing);
    vm.run_main().unwrap_err()
}

#[test]
fn question_mark_traces_to_main_by_default() {
    let src = "
        fn inner() -> Result<i64, str> { Err(\"boom\") }
        fn middle() -> Result<i64, str> { Ok(inner()? + 1) }
        fn main() -> Result<(), str> { middle()?; Ok(()) }
    ";
    let error = run_for_error(src, true);
    assert_eq!(error.message(), "main returned an error: boom");
    // Innermost `?` first: inner()? inside middle, then middle()? in main.
    assert_eq!(error.notes().len(), 2);
    assert!(
        error.notes().iter().all(|note| note.contains("`?`")),
        "{:?}",
        error.notes()
    );
    // The runtime can turn tracing off.
    assert!(run_for_error(src, false).notes().is_empty());
}

#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
#[test]
fn std_process_spawns_and_waits_for_a_child() {
    let src = r#"
        fn main() -> Result<(), str> {
            let io = std::io;
            let child = std::process::spawn("true", [])?;
            io::println("pid > 0: {}", child.pid() > 0);
            io::println("exit code: {}", child.wait()?);
            Ok(())
        }
    "#;
    assert_eq!(run(src), Ok("pid > 0: true\nexit code: 0\n".into()));
}

#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
#[test]
fn std_process_spawn_reports_a_missing_program() {
    let src = r#"fn main() { std::io::println("{}", std::process::spawn("this-program-does-not-exist", []).is_err()); }"#;
    assert_eq!(run(src), Ok("true\n".into()));
}

#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
#[test]
fn std_process_kill_stops_a_running_child() {
    let src = r#"
        fn main() -> Result<(), str> {
            let child = std::process::spawn("sleep", ["5"])?;
            let still_running = child.try_wait()?;
            std::io::println("{}", still_running);
            child.kill()?;
            child.wait()?;
            Ok(())
        }
    "#;
    assert_eq!(run(src), Ok("None\n".into()));
}

#[test]
fn test_all_examples() {
    with_repo_cwd(|repo| {
        let main_xur = repo.join("example/main.xur");
        let registry = Arc::new(xur_std::registry());
        let natives = Box::new(Arc::clone(&registry));
        let (program, diags) = Program::load(
            &main_xur,
            Box::new(RealFileLoader),
            natives,
            Some(xur_std::PRELUDE),
        )
        .expect("failed to load example/main.xur");
        assert!(diags.is_empty(), "compile errors: {diags:?}");

        let output = Output::default();
        let vm = Vm::new(program, registry, Box::new(output.clone()));
        let result = vm.run_fn("test_all").expect("no test_all function");
        let printed = String::from_utf8(output.0.lock().unwrap().clone()).unwrap();

        let value =
            result.unwrap_or_else(|e| panic!("test_all failed: {}\n{printed}", e.message()));
        let passed = match value {
            xur_runtime::Value::Int(n) => n
                .to_i64()
                .expect("test_all returned an int that doesn't fit i64"),
            other => panic!("test_all returned {other:?}, expected i64"),
        };
        assert!(
            passed > 10,
            "test_all only ran {passed} examples, expected >10"
        );
    });
}

/// Runs `f` with the process working directory at the repo root, serialized
/// against other such tests and restored afterward (even on panic), so the
/// chdir cannot race with or leak into other tests.
fn with_repo_cwd<R>(f: impl FnOnce(&Path) -> R) -> R {
    use std::sync::Mutex;
    static CWD_LOCK: Mutex<()> = Mutex::new(());
    struct Restore(Option<std::path::PathBuf>);
    impl Drop for Restore {
        fn drop(&mut self) {
            if let Some(dir) = self.0.take() {
                let _ = std::env::set_current_dir(dir);
            }
        }
    }
    let _lock = CWD_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let _restore = Restore(std::env::current_dir().ok());
    let repo = Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .unwrap()
        .parent()
        .unwrap();
    std::env::set_current_dir(repo).expect("failed to chdir to repo root");
    f(repo)
}

#[test]
fn integer_width_arithmetic_wraps_and_preserves_type() {
    // Byte indexing yields narrow (u8) values; these exercise the width rules,
    // checking both the resulting value and its type via any::type_of.
    let src = r#"
        use std::assert;
        use std::any;
        fn main() {
            let d = b"\xc8\x64\x01\x00";  // [200, 100, 1, 0], all u8
            assert::is_eq(u8, any::type_of(d[0]));
            // Overflow wraps to the operand width (u8): 200 + 100 == 44 : u8.
            assert::is_eq(d[0] + d[1], 44);
            assert::is_eq(u8, any::type_of(d[0] + d[1]));
            // A shift keeps the LEFT operand's type and masks the count to its
            // width, so 1u8 << 9 == 1u8 << 1 == 2 : u8 (not a widened 512).
            assert::is_eq(d[2] << 9, 2);
            assert::is_eq(u8, any::type_of(d[2] << 9));
            // A literal takes its typed operand's type: d[0] * 2 is u8
            // arithmetic (400 wraps to 144), and d[0] | 1 is the u8 201.
            assert::is_eq(d[0] * 2, 144);
            assert::is_eq(u8, any::type_of(d[0] * 2));
            assert::is_eq(d[0] | 1, 201);
            assert::is_eq(u8, any::type_of(d[0] | 1));
        }
    "#;
    assert_eq!(run(src), Ok(String::new()));
}

#[test]
fn float_arithmetic_preserves_width() {
    // read_f32_le yields an f32; f32 + f32 stays f32 (checked via type_of) and
    // keeps f32 precision: 0.1 + 0.2 rounds to exactly 0.3, not 0.30000000447…
    let src = r#"
        use std::assert;
        use std::any;
        fn main() {
            let d = std::bytes::zeroed(8);
            d.write_f32_le(0, 0.1);
            d.write_f32_le(4, 0.2);
            let a = d.read_f32_le(0);
            assert::is_eq(f32, any::type_of(a));
            let sum = a + d.read_f32_le(4);
            assert::is_eq(f32, any::type_of(sum));
            std::io::println("{}", sum);
        }
    "#;
    assert_eq!(run(src), Ok("0.3\n".into()));
}

#[test]
fn repr_enum_equality_is_type_scoped() {
    // A repr-enum variant coerces to its discriminant only against an int, not
    // against a *different* enum that happens to share that discriminant.
    let src = r#"
        use std::assert;
        use std::io;
        #[repr(u32)] enum Color { Red = 1  Green = 2 }
        #[repr(u32)] enum Protection { Read = 1  Write = 2 }
        fn main() {
            // enum vs int still coerces (the intended feature)
            assert::is_eq(Color::Red, 1);
            assert::is_eq(Protection::Read, 1);
            // same enum: same variant equal, different variant not
            assert::is_eq(Color::Red, Color::Red);
            assert::is_ne(Color::Red, Color::Green);
            // different enum types with the same discriminant must NOT be equal
            assert::is_ne(Color::Red, Protection::Read);        // assert::repr_eq path
            assert::is_eq(Color::Red == Protection::Read, false); // values_eq path
            assert::is_eq(Color::Red == 1, true);
            io::println("ok");
        }
    "#;
    assert_eq!(run(src), Ok("ok\n".into()));
}

#[test]
fn list_to_hex_validates_bytes() {
    // Out-of-byte-range element yields an error (propagated via `?`) instead of
    // silently truncating `as u8`.
    let over =
        run(r#"fn main() -> Result<()> { std::io::println("{}", [256].to_hex()?); Ok(()) }"#);
    assert!(over.is_err(), "to_hex should reject 256, got {over:?}");
    // Non-int element errors instead of being silently dropped.
    let nonint =
        run(r#"fn main() -> Result<()> { std::io::println("{}", ["x"].to_hex()?); Ok(()) }"#);
    assert!(
        nonint.is_err(),
        "to_hex should reject a string element, got {nonint:?}"
    );
    // Valid bytes still render.
    let ok = run(
        r#"fn main() -> Result<()> { std::io::println("{}", [255, 0, 16].to_hex()?); Ok(()) }"#,
    );
    assert_eq!(ok, Ok("ff0010\n".into()));
}

#[test]
fn self_aliased_collection_ops_dont_deadlock() {
    // The receiver holds the collection's Mutex for the whole call; a locking
    // argument that aliases it (xs.zip(xs), data.find(data)) must not re-lock.
    let src = r#"
        fn main() {
            let xs = [1, 2, 3];
            let _ = xs.zip(xs);
            let data = std::bytes::from_list([1, 2, 1, 2]);
            let _ = data.find(data);
            let _ = data.starts_with(data);
            std::io::println("ok");
        }
    "#;
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let _ = tx.send(run(src));
    });
    match rx.recv_timeout(std::time::Duration::from_secs(5)) {
        Ok(r) => assert_eq!(r, Ok("ok\n".into())),
        Err(_) => panic!("a self-aliased collection op deadlocked (timed out)"),
    }
}

#[test]
fn deep_recursion_and_captured_closures_survive_register_reuse() {
    // Guards the register-file pool: deep recursion exercises take/recycle of
    // register buffers on the call stack, while the closure capturing `base`
    // must have that capture written back correctly before its frame is
    // recycled into the pool (a stale buffer would corrupt the captured value).
    let src = r#"
fn fact(n: i64) -> i64 { if n <= 1 { 1 } else { n * fact(n - 1) } }
fn main() {
    let base = 10;
    let add_base = |x| x + base;
    std::io::println("{} {}", fact(12), add_base(fact(5)));
}
"#;
    assert_eq!(run(src), Ok("479001600 130\n".into()));
}

#[cfg(feature = "jit")]
#[test]
fn jit_always_still_produces_the_right_answer() {
    // `#[jit(always)]` must never change a program's result. (fib is now
    // compiled, including the recursion; this pins the value regardless.)
    let src = "
        #[jit(always)]
        fn fib(n: i64) -> i64 { if n < 2 { n } else { fib(n - 1) + fib(n - 2) } }
        fn main() { std::io::println(\"{}\", fib(10)); }";
    assert_eq!(run(src), Ok("55\n".into()));
}

#[cfg(feature = "jit")]
#[test]
fn jit_events_report_compiled_functions() {
    // With a sink installed, the JIT reports what it compiled, by name.
    let events = jit_events(
        "
        #[jit(always)]
        fn poly(x: i64) -> i64 { x * x + 3 * x - 1 }
        fn main() { std::io::println(\"{}\", poly(5)); }",
    );
    assert!(
        events.iter().any(|e| e == "poly compiled"),
        "expected a `poly compiled` event, got {events:?}"
    );
}

#[cfg(feature = "jit")]
#[test]
fn jit_fallback_events_say_why() {
    // A fallback names the function once and gives the reason, not a repeat
    // of the name.
    let events = jit_events(
        "
        #[jit(always)]
        fn bump<T>(x: T) -> i64 { x + 1 }
        fn main() { std::io::println(\"{}\", bump(1)); }",
    );
    assert!(
        events
            .iter()
            .any(|e| e.starts_with("bump fallback: register r")
                && e.ends_with("is used as both a heap value and i64")),
        "expected a reasoned `bump` fallback, got {events:?}"
    );
}

#[cfg(feature = "jit")]
#[test]
fn jit_compiles_a_native_function_call() {
    // `std::fmt::format` is a `Def` of a native function, then a dynamic call.
    let src = "
        #[jit(always)]
        fn show(x: i64) -> str { std::fmt::format(\"<{}>\", x) }
        fn main() { std::io::println(\"{}\", show(7)); }";
    let (out, vm) = run_and_vm(src);
    assert_eq!(out, Ok("<7>\n".into()));
    assert!(any_compiled(&vm), "show should have run as native JIT code");
}

#[cfg(feature = "jit")]
#[test]
fn jit_compiles_a_numeric_constant() {
    // A `Def` of an i64 constant used natively unboxes to a native i64.
    let src = "
        const LIMIT: i64 = 10;
        #[jit(always)]
        fn over(x: i64) -> bool { x > LIMIT }
        fn main() { std::io::println(\"{} {}\", over(11), over(3)); }";
    let (out, vm) = run_and_vm(src);
    assert_eq!(out, Ok("true false\n".into()));
    assert!(any_compiled(&vm), "over should have run as native JIT code");
}

#[cfg(feature = "jit")]
#[test]
fn jit_compiles_function_and_constructor_values() {
    // A Xur function and a tuple-struct constructor, each loaded as a value
    // and called through it.
    let src = "
        struct Point(i64, i64);
        fn double(x: i64) -> i64 { x * 2 }
        #[jit(always)]
        fn via_value(x: i64) -> i64 { let f = double; f(x) }
        #[jit(always)]
        fn make(a: i64) -> Point { let mk = Point; mk(a, a + 1) }
        fn main() {
            let p = make(1);
            std::io::println(\"{} {} {}\", via_value(21), p.0, p.1);
        }";
    let events = jit_events(src);
    for name in ["via_value", "make"] {
        assert!(
            events.iter().any(|e| *e == format!("{name} compiled")),
            "expected `{name} compiled`, got {events:?}"
        );
    }
    assert_eq!(run(src), Ok("42 1 2\n".into()));
}

#[cfg(feature = "jit")]
#[test]
fn jit_runs_a_decorated_function_value_through_its_decorator() {
    // Loading a decorated function as a value goes through `def_value`, so the
    // decorator wraps it exactly as when interpreted.
    let src = "
        fn plus_one(f: fn(i64) -> i64) -> fn(i64) -> i64 { |x| f(x) + 1 }
        #[decorate(plus_one)]
        fn base(x: i64) -> i64 { x * 10 }
        #[jit(always)]
        fn call_it(x: i64) -> i64 { let f = base; f(x) }
        fn main() { std::io::println(\"{}\", call_it(4)); }";
    let (out, vm) = run_and_vm(src);
    assert_eq!(out, Ok("41\n".into()));
    assert!(
        any_compiled(&vm),
        "call_it should have run as native JIT code"
    );
}

#[cfg(feature = "jit")]
#[test]
fn jit_compiled_unwrap_of_none_raises_like_the_interpreter() {
    // `Option::unwrap` now compiles (its `std::panic` is a `Def`); unwrapping
    // `None` in compiled code raises the interpreter's exact error.
    // 200 calls make `unwrap` hot, so it is compiled before the `None` call.
    let src = "
        fn main() {
            let total = 0;
            for i in 0..200 { total = total + Some(i).unwrap(); }
            let none: Option<i64> = None;
            none.unwrap();
        }";
    let (events, result) = run_with_jit_events(src);
    assert!(
        events.iter().any(|e| e == "Option::unwrap compiled"),
        "expected `Option::unwrap compiled`, got {events:?}"
    );
    assert_eq!(result, Err("called `unwrap` on `None`".into()));
}

#[cfg(feature = "jit")]
#[test]
fn jit_compiles_calls_to_unit_functions() {
    // Functions without `-> T` whose bodies end in a statement or an `if`
    // return `()`; a caller (like a UI draw routine) can call them.
    let src = "
        struct S { n: i64 }
        fn bump(s: S) { s.n; }
        fn maybe(s: S, x: i64) { bump(s); if x > 1 { bump(s); } }
        fn forward(s: S) { bump(s) }
        fn five() { 5 }
        #[jit(always)]
        fn draw(s: S, x: i64) -> i64 { maybe(s, x); forward(s); five() + x }
        #[jit(always)]
        fn unit_of(s: S) -> bool { maybe(s, 3) == () }
        fn main() {
            let s = S { n: 1 };
            std::io::println(\"{} {} {}\", draw(s, 2), unit_of(s), maybe(s, 0) == ());
        }";
    let (out, _) = run_and_vm(src);
    assert_eq!(out, Ok("7 true true\n".into()));
    let events = jit_events(src);
    for name in ["draw", "unit_of", "maybe", "forward", "five"] {
        assert!(
            events.iter().any(|e| e == &format!("{name} compiled")),
            "{name} should compile: {events:?}"
        );
    }
}

#[cfg(feature = "jit")]
#[test]
fn jit_ignores_dead_blocks_when_typing() {
    // `None => return 0` leaves a dead block assigning `()` to the match
    // result. It must not type that result (the heap `K`) as a native int,
    // or the projection of the `Some` payload fails at runtime.
    let src = "
        struct K { x: i64 }
        impl K { fn twice(self, n: i64) -> i64 { self.x * n } }
        #[jit(always)]
        fn f(o: Option<K>, n: i64) -> i64 {
            let k = match o { Some(k) => k, None => return 0 };
            k.twice(n)
        }
        fn main() { std::io::println(\"{} {}\", f(Some(K { x: 4 }), 2), f(None, 2)); }";
    let (out, vm) = run_and_vm(src);
    assert_eq!(out, Ok("8 0\n".into()));
    assert!(any_compiled(&vm), "f should have run as native JIT code");
}

#[cfg(feature = "jit")]
#[test]
fn jit_compiles_an_early_return_match_on_a_self_field() {
    // The shape that failed in a game script: match a field of `self` with an
    // early return, call a method on the payload, read a cell through it.
    let src = "
        use std::cell;
        struct Stats { health: cell::Cell }
        struct Kit { x: i64 }
        impl Kit { fn bind(self, n: i64) -> Stats { Stats { health: cell::new(1.5) } } }
        struct Trainer { stats: Option<Kit> }
        impl Trainer {
            #[jit(always)]
            fn current(self, n: i64, key: str) -> f64 {
                let k = match self.stats { Some(k) => k, None => return 0.0 };
                let b = k.bind(n);
                if key == \"health\" { b.health.get() } else { 0.0 }
            }
        }
        fn main() {
            let t = Trainer { stats: Some(Kit { x: 1 }) };
            std::io::println(\"{} {}\", t.current(1, \"health\"), t.current(1, \"other\"));
        }";
    let (out, vm) = run_and_vm(src);
    assert_eq!(out, Ok("1.5 0\n".into()));
    assert!(
        any_compiled(&vm),
        "Trainer::current should have run as native JIT code"
    );
}

#[cfg(feature = "jit")]
#[test]
fn jit_compiles_a_generic_function() {
    // A `T` value is held as a whole `Value`, so one compiled `id` returns an
    // int and a string alike.
    let src = "
        #[jit(always)]
        fn id<T>(x: T) -> T { x }
        fn main() { std::io::println(\"{} {}\", id(5), id(\"five\")); }";
    let (out, vm) = run_and_vm(src);
    assert_eq!(out, Ok("5 five\n".into()));
    assert!(any_compiled(&vm), "id should have run as native JIT code");
}

#[cfg(feature = "jit")]
#[test]
fn jit_compiles_option_predicates() {
    // `Option::is_some`/`is_none` are generic methods with a typed `self`.
    let events = jit_events(
        "
        fn main() {
            let some = Some(3);
            let none: Option<i64> = None;
            let hits = 0;
            for i in 0..200 { if some.is_some() && none.is_none() { hits = hits + 1; } }
            std::io::println(\"{}\", hits);
        }",
    );
    for name in ["Option::is_some", "Option::is_none"] {
        assert!(
            events.iter().any(|e| *e == format!("{name} compiled")),
            "expected `{name} compiled`, got {events:?}"
        );
    }
}

/// Runs `src`'s `main` with a JIT event sink installed and returns each event
/// as `"<name> compiled"` or `"<name> fallback: <reason>"`. `main` must succeed.
#[cfg(feature = "jit")]
fn jit_events(src: &str) -> Vec<String> {
    let (events, result) = run_with_jit_events(src);
    assert_eq!(result, Ok(()));
    events
}

/// Runs `src`'s `main` with a JIT event sink installed; returns the events (as
/// in [`jit_events`]) and `main`'s result as its error message, if it raised.
#[cfg(feature = "jit")]
fn run_with_jit_events(src: &str) -> (Vec<String>, Result<(), String>) {
    let registry = Arc::new(xur_std::registry());
    let loader = MemoryFileLoader::new([("main.xur", src)]);
    let (program, diags) = Program::load(
        Path::new("main.xur"),
        Box::new(loader),
        Box::new(Arc::clone(&registry)),
        Some(xur_std::PRELUDE),
    )
    .unwrap();
    assert!(diags.is_empty(), "{diags:?}");

    let vm = Vm::new(program, registry, Box::new(Output::default()));
    let events: Arc<std::sync::Mutex<Vec<String>>> = Arc::default();
    let collected = Arc::clone(&events);
    vm.set_jit_events(Box::new(move |event: &crate::JitEvent| {
        let tag = match &event.outcome {
            crate::JitOutcome::Compiled => "compiled".to_owned(),
            crate::JitOutcome::Fallback { reason } => format!("fallback: {reason}"),
        };
        collected
            .lock()
            .unwrap()
            .push(format!("{} {tag}", event.name));
    }));
    let result = vm.run_main().map(|_| ()).map_err(|e| e.into_message());
    let events = events.lock().unwrap().clone();
    (events, result)
}

#[cfg(feature = "jit")]
#[test]
fn jit_eager_pass_runs_and_falls_back() {
    // `#[jit(eager)]` triggers compile-before-call; with no codegen yet it
    // caches as unsupported and the call interprets.
    let src = "
        #[jit(eager)]
        fn add(a: i64, b: i64) -> i64 { a + b }
        fn main() { std::io::println(\"{}\", add(2, 3)); }";
    assert_eq!(run(src), Ok("5\n".into()));
}

#[cfg(feature = "jit")]
#[test]
fn jit_runs_a_compiled_integer_function() {
    // `poly` is single-block i64 arithmetic, so the JIT compiles it and the
    // call runs native code through `run_compiled` (not the interpreter).
    let src = "
        #[jit(always)]
        fn poly(x: i64) -> i64 { x * x + 3 * x - 1 }
        fn main() { std::io::println(\"{}\", poly(5)); }";
    let (out, vm) = run_and_vm(src);
    assert_eq!(out, Ok("39\n".into()));
    assert!(
        any_compiled(&vm),
        "poly should have run as native JIT code, not interpreted"
    );
}

/// Runs `src`'s `main` and returns both its output and the VM, so a test can
/// inspect per-VM JIT state (unlike the global `JIT_RUNS` counter, this is not
/// racy under parallel test runs).
#[cfg(feature = "jit")]
fn run_and_vm(src: &str) -> (Result<String, String>, Vm) {
    let registry = Arc::new(xur_std::registry());
    let loader = MemoryFileLoader::new([("main.xur", src)]);
    let (program, diags) = Program::load(
        Path::new("main.xur"),
        Box::new(loader),
        Box::new(Arc::clone(&registry)),
        Some(xur_std::PRELUDE),
    )
    .unwrap();
    assert!(diags.is_empty(), "{diags:?}");
    let output = Output::default();
    let vm = Vm::new(program, registry, Box::new(output.clone()));
    let result = vm.run_main();
    let printed = String::from_utf8(output.0.lock().unwrap().clone()).unwrap();
    (result.map(|_| printed).map_err(|e| e.into_message()), vm)
}

/// Whether the VM has compiled any function to native code. `#[jit(always)]`
/// records `Some` for a compiled function (and `None` only when codegen is
/// unsupported), so `Some` anywhere proves real compilation happened.
#[cfg(feature = "jit")]
fn any_compiled(vm: &Vm) -> bool {
    vm.shared
        .jit_code
        .read()
        .unwrap()
        .values()
        .any(|c| c.is_some())
}

/// Whether the root-module function `name` was compiled to native code in this
/// VM. Unlike the global `JIT_RUNS` counter, this is per-VM and names the exact
/// function, so a test is neither masked by a sibling's compilation nor fooled
/// when its own function silently bailed.
#[cfg(feature = "jit")]
fn compiled_fn(vm: &Vm, name: &str) -> bool {
    use xur_resolve::{DefKind, Namespace, Res};
    use xur_span::Symbol;
    let program = vm.program();
    let resolutions = program.resolutions();
    let root = resolutions.module_defs[program.krate.root.0];
    let Some(Res::Def(DefKind::Fn, def)) =
        resolutions.lookup(root, Namespace::Value, Symbol::intern(name))
    else {
        panic!("no fn `{name}` in the root module");
    };
    vm.shared
        .jit_code
        .read()
        .unwrap()
        .get(&def)
        .is_some_and(|c| c.is_some())
}

#[cfg(feature = "jit")]
#[test]
fn jit_compiles_unsigned_and_narrow_int_literal_arithmetic() {
    // An integer literal takes the type of the operand it meets, so `n + 1`
    // with a u64/usize/narrow `n` is arithmetic in that type, wrapping at its
    // width, and compiles. Each result is the interpreter's.
    for (ty, arg, expect) in [
        ("usize", "41", "42"),
        ("u64", "41", "42"),
        ("u8", "200", "201"),
        ("u8", "255", "0"), // 255 + 1 wraps to 0 at 8 bits
        ("i32", "41", "42"),
    ] {
        let src = format!(
            "#[jit(always)]
             fn f(n: {ty}) -> {ty} {{ n + 1 }}
             fn main() {{ std::io::println(\"{{}}\", f({arg})); }}"
        );
        let (out, vm) = run_and_vm(&src);
        assert_eq!(out, Ok(format!("{expect}\n")), "wrong result for {ty}");
        assert!(
            compiled_fn(&vm, "f"),
            "`f` with a {ty} parameter should compile to native code"
        );
    }
}

#[cfg(feature = "jit")]
#[test]
fn disable_jit_overrides_explicit_jit_always() {
    // `poly` is a compilable integer kernel.
    let body = "#[jit(always)]
        fn poly(x: i64) -> i64 { x * x + 3 * x - 1 }
        fn main() { std::io::println(\"{}\", poly(5)); }";

    // Control: without the switch, `#[jit(always)]` compiles poly.
    let (out, vm) = run_and_vm(body);
    assert_eq!(out, Ok("39\n".into()));
    assert!(!vm.shared.jit_disabled);
    assert!(any_compiled(&vm), "control: #[jit(always)] should compile");

    // With `#![disable_jit]` on the entrypoint, nothing compiles — the explicit
    // `#[jit(always)]` is overridden — yet the program still runs (interpreted).
    let (out, vm) = run_and_vm(&format!("#![disable_jit]\n{body}"));
    assert_eq!(out, Ok("39\n".into()));
    assert!(vm.shared.jit_disabled);
    assert!(
        !any_compiled(&vm),
        "disable_jit must suppress all compilation, even #[jit(always)]"
    );
}

#[cfg(feature = "jit")]
#[test]
fn disable_auto_jit_stops_adaptive_but_keeps_explicit_jit() {
    // `#![disable_auto_jit]` turns off hotpath detection only: an explicit
    // `#[jit(always)]` still compiles, unlike under `#![disable_jit]`.
    let src = "#![disable_auto_jit]
        #[jit(always)]
        fn poly(x: i64) -> i64 { x * x + 3 * x - 1 }
        fn main() { std::io::println(\"{}\", poly(5)); }";
    let (out, vm) = run_and_vm(src);
    assert_eq!(out, Ok("39\n".into()));
    assert!(
        !vm.shared.jit_disabled,
        "disable_auto_jit is not a hard off"
    );
    assert!(
        !vm.shared.adaptive_jit,
        "disable_auto_jit turns off adaptive detection"
    );
    assert!(
        any_compiled(&vm),
        "an explicit #[jit(always)] still compiles under disable_auto_jit"
    );
}

#[cfg(feature = "jit")]
#[test]
fn jit_runs_a_compiled_loop() {
    // A `while` loop of i64 arithmetic + comparison: multiple blocks, branches,
    // no calls/div — the JIT compiles it and runs it as native code.
    let src = "
        #[jit(always)]
        fn sum_squares(n: i64) -> i64 {
            let total = 0;
            let i = 0;
            while i < n { total = total + i * i; i = i + 1; }
            total
        }
        fn main() { std::io::println(\"{}\", sum_squares(5)); }";
    let (out, vm) = run_and_vm(src);
    assert_eq!(out, Ok("30\n".into())); // 0+1+4+9+16
    assert!(
        any_compiled(&vm),
        "the loop should have run as native JIT code"
    );
}

#[cfg(feature = "jit")]
#[test]
fn jit_runs_compiled_division_and_shifts() {
    // div, rem, and both shifts in one compiled function.
    let src = "
        #[jit(always)]
        fn mix(a: i64, b: i64) -> i64 { (a / b) + (a % b) + (a << 1) + (a >> 1) }
        fn main() { std::io::println(\"{}\", mix(17, 5)); }";
    // 17/5=3, 17%5=2, 17<<1=34, 17>>1=8 => 47. Matches the interpreter.
    let (out, vm) = run_and_vm(src);
    assert_eq!(out, Ok("47\n".into()));
    assert!(any_compiled(&vm), "mix should have run as native JIT code");
}

#[cfg(feature = "jit")]
#[test]
fn jit_runs_a_compiled_modular_loop() {
    // The `%` in the loop body is what `benchmark/cases/loop.xur` needs; it now
    // compiles rather than falling back.
    let src = "
        #[jit(always)]
        fn modsum(n: i64) -> i64 {
            let sum = 0;
            let i = 0;
            while i < n { sum = (sum + i * i) % 1000000007; i = i + 1; }
            sum
        }
        fn main() { std::io::println(\"{}\", modsum(100)); }";
    let (out, vm) = run_and_vm(src);
    assert_eq!(out, Ok("328350\n".into())); // sum of i*i for i in 0..100
    assert!(
        any_compiled(&vm),
        "the modular loop should have run as native JIT code"
    );
}

#[cfg(feature = "jit")]
#[test]
fn jit_compiled_divide_by_zero_raises() {
    // The compiled zero-guard reproduces the interpreter's error exactly.
    let src = "
        #[jit(always)]
        fn div(a: i64, b: i64) -> i64 { a / b }
        fn main() { std::io::println(\"{}\", div(1, 0)); }";
    assert_eq!(run(src), Err("attempt to divide by zero".into()));
}

#[cfg(feature = "jit")]
#[test]
fn jit_compiles_a_direct_call() {
    // One compiled function calls another; the call runs through the trampoline
    // rather than falling back to the interpreter.
    let src = "
        #[jit(always)]
        fn square(x: i64) -> i64 { x * x }
        #[jit(always)]
        fn sum_squares(a: i64, b: i64) -> i64 { square(a) + square(b) }
        fn main() { std::io::println(\"{}\", sum_squares(3, 4)); }";
    let (out, vm) = run_and_vm(src);
    assert_eq!(out, Ok("25\n".into())); // 9 + 16
    assert!(
        any_compiled(&vm),
        "sum_squares/square should have run as native JIT code"
    );
}

#[cfg(feature = "jit")]
#[test]
fn jit_attribute_on_a_method_is_honoured() {
    // `#[jit(always)]` on an impl method compiles it on its first call, like on
    // a free function: the attribute is recorded for methods too.
    let src = "
        struct S { x: i64 }
        impl S {
            #[jit(always)]
            fn twice(self) -> i64 { self.x * 2 }
        }
        fn main() { std::io::println(\"{}\", S { x: 21 }.twice()); }";
    let (out, vm) = run_and_vm(src);
    assert_eq!(out, Ok("42\n".into()));
    assert!(
        any_compiled(&vm),
        "S::twice should have run as native JIT code"
    );
}

#[cfg(feature = "jit")]
#[test]
fn jit_runs_compiled_recursion() {
    // Recursive fib: each level re-enters `run_compiled` through the call
    // helper, so this is native all the way down and matches the interpreter.
    let src = "
        #[jit(always)]
        fn fib(n: i64) -> i64 { if n < 2 { n } else { fib(n - 1) + fib(n - 2) } }
        fn main() { std::io::println(\"{}\", fib(20)); }";
    let (out, vm) = run_and_vm(src);
    assert_eq!(out, Ok("6765\n".into())); // fib(20)
    assert!(any_compiled(&vm), "fib should have run as native JIT code");
}

#[cfg(feature = "jit")]
#[test]
fn jit_compiles_mutual_recursion() {
    // `is_even`/`is_odd` call each other; both are compiled into one group, so
    // the cross-calls are direct native calls (not trampolines).
    let src = "
        #[jit(always)]
        fn is_even(n: i64) -> i64 { if n == 0 { 1 } else { is_odd(n - 1) } }
        #[jit(always)]
        fn is_odd(n: i64) -> i64 { if n == 0 { 0 } else { is_even(n - 1) } }
        fn main() { std::io::println(\"{} {}\", is_even(100), is_odd(100)); }";
    let (out, vm) = run_and_vm(src);
    assert_eq!(out, Ok("1 0\n".into())); // 100 is even
    assert!(
        any_compiled(&vm),
        "is_even/is_odd should have run as native JIT code"
    );
}

#[cfg(feature = "jit")]
#[test]
fn jit_calls_an_uncompilable_callee_through_the_trampoline() {
    // `describe` has a string constant, so it isn't compilable and stays out of
    // the group; `compute`'s call to it falls back to the trampoline (VM
    // dispatch), while `compute` itself still runs native. Result must be right.
    let src = "
        fn describe(n: i64) -> i64 { let s = \"ignored\"; n * 2 }
        #[jit(always)]
        fn compute(n: i64) -> i64 { describe(n) + 1 }
        fn main() { std::io::println(\"{}\", compute(5)); }";
    let (out, vm) = run_and_vm(src);
    assert_eq!(out, Ok("11\n".into())); // describe(5)=10, +1
    assert!(
        any_compiled(&vm),
        "compute should have run as native JIT code"
    );
}

#[cfg(feature = "jit")]
#[test]
fn jit_runs_compiled_float_arithmetic() {
    // A pure-f64 polynomial: f64 consts, mul, add — all native, matching the
    // interpreter bit-for-bit.
    let src = "
        #[jit(always)]
        fn poly(x: f64) -> f64 { x * x + 2.0 * x + 1.0 }
        fn main() { std::io::println(\"{}\", poly(3.0)); }";
    let (out, vm) = run_and_vm(src);
    assert_eq!(out, Ok("16\n".into())); // 9 + 6 + 1
    assert!(any_compiled(&vm), "poly should have run as native JIT code");
}

#[cfg(feature = "jit")]
#[test]
fn jit_runs_a_mixed_int_float_loop() {
    // An i64 loop counter alongside an f64 accumulator — the two register types
    // coexist (xur never mixes them in one op), and the function is call-free.
    let src = "
        #[jit(always)]
        fn fsum(n: i64) -> f64 {
            let s = 0.0;
            let i = 0;
            while i < n { s = s + 2.0; i = i + 1; }
            s
        }
        fn main() { std::io::println(\"{}\", fsum(5)); }";
    let (out, vm) = run_and_vm(src);
    assert_eq!(out, Ok("10\n".into())); // 2.0 * 5
    assert!(any_compiled(&vm), "fsum should have run as native JIT code");
}

#[cfg(feature = "jit")]
#[test]
fn jit_float_ordered_comparison_matches_normal_and_nan() {
    // A non-NaN ordered comparison works natively...
    let ok = "
        #[jit(always)]
        fn lt(a: f64, b: f64) -> i64 { if a < b { 1 } else { 0 } }
        fn main() { std::io::println(\"{}\", lt(1.5, 2.5)); }";
    assert_eq!(run(ok), Ok("1\n".into()));
    // ...and a NaN operand raises, exactly as the interpreter does.
    let nan = "
        #[jit(always)]
        fn lt(a: f64, b: f64) -> i64 { if a < b { 1 } else { 0 } }
        fn main() { let z = 0.0; std::io::println(\"{}\", lt(z / z, 1.0)); }";
    assert_eq!(run(nan), Err("cannot apply `<` to float and float".into()));
}

#[cfg(feature = "jit")]
#[test]
fn jit_compiles_a_float_function_that_calls() {
    // `uses` touches f64 *and* calls `helper`; both compile and the call is a
    // direct native call passing/returning f64. (The old "float + call" cut
    // used to force this to interpret.)
    let src = "
        #[jit(always)]
        fn helper(x: f64) -> f64 { x + 1.0 }
        #[jit(always)]
        fn uses(x: f64) -> f64 { helper(x) * 2.0 }
        fn main() { std::io::println(\"{}\", uses(3.0)); }";
    let (out, vm) = run_and_vm(src);
    assert_eq!(out, Ok("8\n".into())); // (3+1) * 2
    assert!(any_compiled(&vm), "uses should have run as native JIT code");
}

#[cfg(feature = "jit")]
#[test]
fn jit_float_result_through_the_trampoline() {
    // `describe` uses a string constant, so it isn't in the kernel and is
    // reached through the trampoline — but it returns f64, so the trampoline
    // carries the f64 result back into the compiled `uses`.
    let src = "
        #[jit(always)]
        fn describe(x: f64) -> f64 { let s = \"hi\"; x + 1.0 }
        #[jit(always)]
        fn uses(x: f64) -> f64 { describe(x) * 2.0 }
        fn main() { std::io::println(\"{}\", uses(3.0)); }";
    let (out, vm) = run_and_vm(src);
    assert_eq!(out, Ok("8\n".into())); // (3+1) * 2
    assert!(
        any_compiled(&vm),
        "uses should have run as native JIT code (describe via trampoline)"
    );
}

#[test]
fn jit_example_float_compose_runs() {
    // The `example/jit` script runs correctly whether or not the `jit` feature
    // is enabled (the attribute is a no-op without it); the other tests prove
    // the native path. This keeps the shipped example valid.
    let src = include_str!("../../../example/jit/float_compose.xur");
    assert_eq!(run(src), Ok("25\n".into()));
}

#[test]
fn jit_example_conversions_runs() {
    let src = include_str!("../../../example/jit/conversions.xur");
    assert_eq!(run(src), Ok("5\n1250\n".into()));
}

#[test]
fn jit_example_range_sum_runs() {
    let src = include_str!("../../../example/jit/range_sum.xur");
    assert_eq!(run(src), Ok("5050\n".into()));
}

#[test]
fn jit_example_f32_dot_runs() {
    let src = include_str!("../../../example/jit/f32_dot.xur");
    assert_eq!(run(src), Ok("11\n".into()));
}

#[test]
fn jit_example_control_basics_runs() {
    let src = include_str!("../../../example/jit/control_basics.xur");
    assert_eq!(run(src), Ok("true\nfalse\n20\n-1\n1\n".into()));
}

#[cfg(feature = "jit")]
#[test]
fn jit_compiles_logical_not() {
    // `!` is a native compare-to-zero on a 0/1 bool; `&&` short-circuits through
    // branches. The whole function compiles.
    let src = "
        #[jit(always)]
        fn neither(a: bool, b: bool) -> bool { !a && !b }
        fn main() {
            std::io::println(\"{} {} {}\",
                neither(false, false), neither(true, false), neither(false, true));
        }";
    let (out, vm) = run_and_vm(src);
    assert_eq!(out, Ok("true false false\n".into()));
    assert!(compiled_fn(&vm, "neither"), "neither should compile");
}

#[cfg(feature = "jit")]
#[test]
fn jit_integer_match_raises_no_match() {
    // A non-exhaustive integer match: a matched value compiles and runs; an
    // unmatched one hits the `NoMatch` terminator, which raises the
    // interpreter's exact message (the JIT and interpreter messages match).
    let jit = "#[jit(always)]
        fn classify(n: i64) -> i64 { match n { 1 => 10, 2 => 20, 3 => 30 } }
        fn main() { std::io::println(\"{}\", classify(ARG)); }";
    let interp = "fn classify(n: i64) -> i64 { match n { 1 => 10, 2 => 20, 3 => 30 } }
        fn main() { std::io::println(\"{}\", classify(ARG)); }";
    // A matched value: compiled, correct.
    let (out, vm) = run_and_vm(&jit.replace("ARG", "2"));
    assert_eq!(out, Ok("20\n".into()));
    assert!(compiled_fn(&vm, "classify"), "classify should compile");
    // An unmatched value: the compiled NoMatch raises exactly as the
    // interpreter does.
    let miss = jit.replace("ARG", "9");
    assert!(run(&miss).is_err());
    assert_eq!(run(&miss), run(&interp.replace("ARG", "9")));
}

#[cfg(feature = "jit")]
#[test]
fn jit_compiles_unreachable_tail() {
    // Both arms of the `if` return, so the merge block is an `Unreachable` tail.
    // The JIT compiles it (a raise it never reaches) instead of bailing.
    let src = "
        #[jit(always)]
        fn sign(n: i64) -> i64 { if n > 0 { return 1; } else { return 0 - 1; } }
        fn main() { std::io::println(\"{} {}\", sign(0 - 5), sign(7)); }";
    let (out, vm) = run_and_vm(src);
    assert_eq!(out, Ok("-1 1\n".into()));
    assert!(compiled_fn(&vm, "sign"), "sign should compile");
}

#[test]
fn jit_example_match_tests_runs() {
    let src = include_str!("../../../example/jit/match_tests.xur");
    assert_eq!(run(src), Ok("2\n0\n1\n0\n1\n".into()));
}

#[cfg(feature = "jit")]
#[test]
fn jit_compiles_pattern_predicates() {
    // `IsCtor` (enum variant), `IsList` (length), `IsRecord` (struct type):
    // predicates over a heap receiver, each a native bool via a trampoline. The
    // matched values are built by the interpreter and passed in as heap params.
    let src = "
        enum Light { Red Yellow Green }
        struct Point { x: i64 y: i64 }
        #[jit(always)] fn go(l: Light) -> i64 {
            match l { Light::Red => 0, Light::Yellow => 1, Light::Green => 2 }
        }
        #[jit(always)] fn is_empty(xs: [i64]) -> i64 { match xs { [] => 1, _ => 0 } }
        #[jit(always)] fn is_point(p: Point) -> i64 { match p { Point { .. } => 1 } }
        fn main() {
            std::io::println(\"{} {} {} {}\",
                go(Light::Green), go(Light::Red), is_empty([]), is_point(Point { x: 1, y: 2 }));
        }";
    let (out, vm) = run_and_vm(src);
    assert_eq!(out, Ok("2 0 1 1\n".into()));
    assert!(compiled_fn(&vm, "go"), "go (IsCtor) should compile");
    assert!(
        compiled_fn(&vm, "is_empty"),
        "is_empty (IsList) should compile"
    );
    assert!(
        compiled_fn(&vm, "is_point"),
        "is_point (IsRecord) should compile"
    );
}

#[test]
fn jit_example_match_destructure_runs() {
    let src = include_str!("../../../example/jit/match_destructure.xur");
    assert_eq!(run(src), Ok("3\n12\n7\n5\n99\n".into()));
}

#[cfg(feature = "jit")]
#[test]
fn jit_compiles_match_with_binding() {
    // `Project` lets a matched value be destructured: an enum-match binding the
    // variant fields, a tuple destructuring `let`, and a list head pattern all
    // compile. The matched values are built by the interpreter and passed in.
    let src = "
        enum Shape { Circle(f64) Rect(f64, f64) }
        #[jit(always)] fn area(s: Shape) -> f64 {
            match s { Shape::Circle(r) => 3.0 * r * r, Shape::Rect(w, h) => w * h }
        }
        #[jit(always)] fn diff(pair: (i64, i64)) -> i64 { let (a, b) = pair; a - b }
        #[jit(always)] fn head_or(xs: [i64], fallback: i64) -> i64 {
            match xs { [first, ..] => first, [] => fallback }
        }
        fn main() {
            std::io::println(\"{} {} {} {} {}\",
                area(Shape::Circle(1.0)), area(Shape::Rect(3.0, 4.0)),
                diff((10, 3)), head_or([5, 6, 7], 0), head_or([], 99));
        }";
    let (out, vm) = run_and_vm(src);
    assert_eq!(out, Ok("3 12 7 5 99\n".into()));
    assert!(
        compiled_fn(&vm, "area"),
        "area (IsCtor + Project) should compile"
    );
    assert!(
        compiled_fn(&vm, "diff"),
        "diff (tuple Project) should compile"
    );
    assert!(
        compiled_fn(&vm, "head_or"),
        "head_or (list Project) should compile"
    );
}

#[cfg(feature = "jit")]
#[test]
fn jit_projects_heap_element() {
    // A projection whose element is itself an owned heap value (a `str` tuple
    // element): `project_heap` clones it into an owned spill slot, then it is
    // returned (heap return) or used (its `len`).
    let src = "
        #[jit(always)] fn first_name(pair: (str, i64)) -> str { let (n, _a) = pair; n }
        #[jit(always)] fn first_len(pair: (str, i64)) -> i64 { let (n, _a) = pair; n.len() }
        fn main() {
            std::io::println(\"{} {}\", first_name((\"ada\", 36)), first_len((\"grace\", 45)));
        }";
    let (out, vm) = run_and_vm(src);
    assert_eq!(out, Ok("ada 5\n".into()));
    assert!(
        compiled_fn(&vm, "first_name"),
        "first_name (heap Project + heap return) should compile"
    );
    assert!(
        compiled_fn(&vm, "first_len"),
        "first_len (heap Project) should compile"
    );
}

#[test]
fn jit_example_adt_build_runs() {
    let src = include_str!("../../../example/jit/adt_build.xur");
    assert_eq!(run(src), Ok("Rect(3, 3)\nCircle(6)\nRect(5, 10)\n".into()));
}

#[cfg(feature = "jit")]
#[test]
fn jit_compiles_adt_construction() {
    // Building an ADT value: from native args (`make_square`) and from a
    // matched-and-bound shape (`scale`), both returned as owned heap values.
    let src = "
        enum Shape { Circle(f64) Rect(f64, f64) }
        #[jit(always)] fn make_square(side: f64) -> Shape { Shape::Rect(side, side) }
        #[jit(always)] fn scale(s: Shape, k: f64) -> Shape {
            match s { Shape::Circle(r) => Shape::Circle(r * k), Shape::Rect(w, h) => Shape::Rect(w * k, h * k) }
        }
        fn main() {
            std::io::println(\"{} {} {}\",
                make_square(3.0), scale(Shape::Circle(2.0), 3.0), scale(Shape::Rect(1.0, 2.0), 5.0));
        }";
    let (out, vm) = run_and_vm(src);
    assert_eq!(out, Ok("Rect(3, 3) Circle(6) Rect(5, 10)\n".into()));
    assert!(
        compiled_fn(&vm, "make_square"),
        "make_square should compile"
    );
    assert!(compiled_fn(&vm, "scale"), "scale should compile");
}

#[cfg(feature = "jit")]
#[test]
fn jit_constructs_adt_with_projected_field() {
    // Reconstructing a variant whose field is a projected value combined with an
    // untyped literal (`Code(n + 1)`). The field has no native type from the
    // expression alone; seeding it from the constructor's declared field type is
    // what lets `n` infer as i64 rather than being misclassified as heap. The
    // str variant exercises a heap field. JIT must match the interpreter.
    let jit = "enum Msg { Text(str) Code(i64) }
        #[jit(always)] fn relabel(m: Msg) -> Msg {
            match m { Msg::Text(t) => Msg::Text(t), Msg::Code(n) => Msg::Code(n + 1) }
        }
        fn main() {
            std::io::println(\"{} {}\", relabel(Msg::Text(\"keep\")), relabel(Msg::Code(41)));
        }";
    let interp = jit.replace("#[jit(always)] ", "");
    let (out, vm) = run_and_vm(jit);
    assert_eq!(out, Ok("Text(\"keep\") Code(42)\n".into()));
    assert!(compiled_fn(&vm, "relabel"), "relabel should compile");
    assert_eq!(run(jit), run(&interp));
}

#[test]
fn jit_example_record_build_runs() {
    let src = include_str!("../../../example/jit/record_build.xur");
    assert_eq!(
        run(src),
        Ok("{ value: 5, next: 6 }\n4096 16\n4096\n".into())
    );
}

#[cfg(feature = "jit")]
#[test]
fn jit_compiles_record_lit() {
    // An anonymous record `@{…}`: the field names are marshalled as a parallel
    // array next to the value cells. The `next` field is a projected-free
    // computed value, exercising native field inference inside a record.
    let src = "
        #[jit(always)] fn pair(n: i64) -> record { @{ lo: n, hi: n * 2 } }
        fn main() { std::io::println(\"{}\", pair(7)); }";
    let (out, vm) = run_and_vm(src);
    assert_eq!(out, Ok("{ lo: 7, hi: 14 }\n".into()));
    assert!(compiled_fn(&vm, "pair"), "pair (RecordLit) should compile");
}

#[cfg(feature = "jit")]
#[test]
fn jit_compiles_native_record() {
    // A native-typed record, both shapes the `Record` instruction takes: named
    // fields of a reflected struct (null-less `names` array) and a positional
    // tuple variant of a reflected enum (null `names`). The VM checks the fields
    // against the Rust shape; JIT must match the interpreter.
    let jit = "use std::re::{ExportLocation, pe::ImageDataDirectory};
        #[jit(always)] fn dir(va: i64) -> ImageDataDirectory {
            ImageDataDirectory { size: 16, virtual_address: va }
        }
        #[jit(always)] fn export(a: i64) -> ExportLocation { ExportLocation::Address(a) }
        fn main() {
            std::io::println(\"{} {}\", dir(4096).virtual_address, export(0x20).0);
        }";
    let interp = jit.replace("#[jit(always)] ", "");
    let (out, vm) = run_and_vm(jit);
    assert_eq!(out, Ok("4096 32\n".into()));
    assert!(compiled_fn(&vm, "dir"), "dir (named Record) should compile");
    assert!(
        compiled_fn(&vm, "export"),
        "export (positional Record) should compile"
    );
    assert_eq!(run(jit), run(&interp));
}

#[test]
fn jit_example_try_operator_runs() {
    let src = include_str!("../../../example/jit/try_operator.xur");
    assert_eq!(
        run(src),
        Ok("Ok(42)\nOverflow\nGot(\"go!\")\nMissing\n".into())
    );
}

#[cfg(feature = "jit")]
#[test]
fn jit_compiles_try_operator() {
    // `?` compiled both ways: `bump`'s payload is a native i64 (the `Ok` field
    // type seeds the `?`-inner), `shout`'s is an owned string. Each `?` either
    // unwraps the payload or early-returns the other variant (`TryReturn`).
    let jit = "#[try(unwrap = \"Ok\")] enum Count { Ok(i64) Overflow }
        #[jit(always)] fn bump(c: Count) -> Count { let n = c?; Count::Ok(n + 1) }
        #[try(unwrap = \"Got\")] enum Load { Got(str) Missing }
        #[jit(always)] fn shout(l: Load) -> Load { let s = l?; Load::Got(s + \"!\") }
        fn main() {
            let io = std::io;
            io::println(\"{} {} {} {}\",
                bump(Count::Ok(41)), bump(Count::Overflow), shout(Load::Got(\"go\")), shout(Load::Missing));
        }";
    let interp = jit.replace("#[jit(always)] ", "");
    let (out, vm) = run_and_vm(jit);
    assert_eq!(out, Ok("Ok(42) Overflow Got(\"go!\") Missing\n".into()));
    assert!(compiled_fn(&vm, "bump"), "bump (native `?`) should compile");
    assert!(compiled_fn(&vm, "shout"), "shout (heap `?`) should compile");
    assert_eq!(run(jit), run(&interp));
}

#[cfg(feature = "jit")]
#[test]
fn jit_try_return_records_the_same_trace_as_the_interpreter() {
    // A `?` that early-returns out of *compiled* code must record its source
    // location exactly as the interpreter does, so the error trace is identical
    // whether or not the function was JIT-compiled. `step` is `#[jit(always)]`
    // and its `?`-inner is a heap string (so it compiles); the error propagates
    // through its compiled `TryReturn` and then main's interpreted `?`.
    let src = "#[jit(always)] fn step(r: Result<str, str>) -> Result<str, str> {
            let s = r?;
            Ok(s + \"!\")
        }
        fn main() -> Result<(), str> { step(Err(\"boom\"))?; Ok(()) }";
    let registry = Arc::new(xur_std::registry());
    let (program, diags) = Program::load(
        Path::new("main.xur"),
        Box::new(MemoryFileLoader::new([("main.xur", src)])),
        Box::new(Arc::clone(&registry)),
        Some(xur_std::PRELUDE),
    )
    .unwrap();
    assert!(diags.is_empty(), "{diags:?}");
    let vm = Vm::new(program, registry, Box::new(Output::default()));
    vm.set_tracing(true);
    let error = vm.run_main().unwrap_err();
    assert!(compiled_fn(&vm, "step"), "step should compile");
    assert_eq!(error.message(), "main returned an error: boom");
    // Innermost `?` first: the one inside compiled `step`, then main's.
    assert_eq!(error.notes().len(), 2, "{:?}", error.notes());
    assert!(
        error.notes().iter().all(|note| note.contains("`?`")),
        "{:?}",
        error.notes()
    );
    // The first note comes from the compiled `TryReturn` in `step` (line 2); it
    // must name `step`'s `?`, proving the compiled path recorded the span.
    assert!(
        error.notes()[0].contains("main.xur:2:"),
        "compiled `?` note should point into `step`: {:?}",
        error.notes()
    );
}

#[cfg(feature = "jit")]
#[test]
fn jit_runs_numeric_intrinsics() {
    // `to_float` + the native float ops, all compiled.
    let src = "
        #[jit(always)]
        fn go(n: i64, x: f64) -> f64 {
            n.to_float() + x.sqrt() + x.floor() + x.ceil() + x.abs()
        }
        fn main() { let neg = 0.0 - 4.0; std::io::println(\"{}\", go(2, 9.0) + neg.abs()); }";
    // 2 + 3 + 9 + 9 + 9 (+ |-4| = 4) = 36
    let (out, vm) = run_and_vm(src);
    assert_eq!(out, Ok("36\n".into()));
    assert!(any_compiled(&vm), "go should have run as native JIT code");
}

#[cfg(feature = "jit")]
#[test]
fn jit_runs_compiled_heap_method_calls() {
    // A heap receiver (`s`) and heap arg (`needle`) passed to method dispatch
    // through the VM, with native (bool/int) results — all compiled. The result
    // types are inferred from use (`contains` -> the `if` condition -> bool;
    // `len` -> the i64 return).
    let src = "
        #[jit(always)]
        fn describe(s: str, needle: str) -> i64 {
            if s.contains(needle) { s.len() } else { 0 }
        }
        fn main() {
            std::io::println(\"{} {}\", describe(\"hello\", \"ell\"), describe(\"hi\", \"zz\"));
        }";
    let (out, vm) = run_and_vm(src);
    assert_eq!(out, Ok("5 0\n".into()));
    assert!(
        any_compiled(&vm),
        "describe should have run as native JIT code"
    );
}

#[cfg(feature = "jit")]
#[test]
fn jit_runs_native_receiver_methods() {
    // `i64::min`/`max` aren't inline intrinsics, so they dispatch through the
    // same method trampoline (native receiver, native args/result).
    let src = "
        #[jit(always)]
        fn f(a: i64, b: i64) -> i64 { a.min(b) + a.max(b) }
        fn main() { std::io::println(\"{}\", f(3, 8)); }";
    let (out, vm) = run_and_vm(src);
    assert_eq!(out, Ok("11\n".into())); // 3 + 8
    assert!(any_compiled(&vm), "f should have run as native JIT code");
}

#[cfg(feature = "jit")]
#[test]
fn jit_runs_compiled_heap_result_chain() {
    // Owned heap results and chaining: `to_upper()`/`trim()` return owned heap
    // temporaries (in the spill area), consumed by a further method; a string
    // literal is an owned heap temp too. All compiled, native (int/bool) final
    // results.
    let src = "
        #[jit(always)]
        fn upper_len(s: str) -> i64 { s.to_upper().len() }
        #[jit(always)]
        fn shouts(s: str) -> bool { s.to_upper().contains(\"HELLO\") }
        #[jit(always)]
        fn trimmed(s: str) -> i64 { s.trim().len() }
        fn main() {
            std::io::println(\"{} {} {} {}\",
                upper_len(\"hello\"), shouts(\"hello world\"), shouts(\"bye\"), trimmed(\"  hi  \"));
        }";
    let (out, vm) = run_and_vm(src);
    assert_eq!(out, Ok("5 true false 2\n".into()));
    assert!(
        any_compiled(&vm),
        "the heap-chain functions should run as native JIT code"
    );
}

#[cfg(feature = "jit")]
#[test]
fn jit_heap_temp_reassigned_in_a_loop() {
    // An owned heap temporary reassigned every iteration reuses one spill slot,
    // so the store must drop the previous value (no leak, no double free), and
    // the final live value is dropped on the normal return.
    let src = "
        #[jit(always)]
        fn acc(s: str, n: i64) -> i64 {
            let total = 0;
            let i = 0;
            while i < n {
                let u = s.to_upper();
                total = total + u.len();
                i = i + 1;
            }
            total
        }
        fn main() { std::io::println(\"{}\", acc(\"abc\", 1000)); }";
    let (out, vm) = run_and_vm(src);
    assert_eq!(out, Ok("3000\n".into())); // 1000 * len("ABC")
    assert!(any_compiled(&vm));
}

#[cfg(feature = "jit")]
#[test]
fn jit_heap_result_raise_matches_interpreter() {
    // A live owned-heap temporary (`u`) exists when the function raises; the
    // raise exit path must drop it and surface the interpreter's exact error.
    let min = "#[jit(always)]
        fn f(s: str, d: i64) -> i64 { let u = s.to_upper(); u.len() / d }
        fn main() { std::io::println(\"{}\", f(\"hello\", 0)); }";
    let jit_err = run(min).unwrap_err();
    let interp = "fn f(s: str, d: i64) -> i64 { let u = s.to_upper(); u.len() / d }
        fn main() { std::io::println(\"{}\", f(\"hello\", 0)); }";
    assert_eq!(Err(jit_err), run(interp));
}

#[cfg(feature = "jit")]
#[test]
fn jit_runs_compiled_heap_returns() {
    // A function that *returns* a heap `Value` (`-> str`) is compiled: the inner
    // clones the returned register into the result slot and the wrapper skips
    // boxing. Covers an owned-slot return (`to_upper()` / a chain), a
    // borrowed-param return (`s`), and a string-literal return.
    let src = "
        #[jit(always)]
        fn shout(s: str) -> str { s.to_upper() }
        #[jit(always)]
        fn echo(s: str) -> str { s }
        #[jit(always)]
        fn trimmed(s: str) -> str { s.trim() }
        #[jit(always)]
        fn chain(s: str) -> str { s.to_upper().trim() }
        #[jit(always)]
        fn greeting() -> str { \"hi\" }
        fn main() {
            std::io::println(\"{} {} [{}] [{}] {}\",
                shout(\"hi\"), echo(\"ok\"), trimmed(\"  x  \"), chain(\"  hi  \"), greeting());
        }";
    let (out, vm) = run_and_vm(src);
    assert_eq!(out, Ok("HI ok [x] [HI] hi\n".into()));
    assert!(
        any_compiled(&vm),
        "the heap-returning functions should run as native JIT code"
    );
}

#[cfg(feature = "jit")]
#[test]
fn jit_heap_return_raise_matches_interpreter() {
    // A heap-returning function that raises *before* its return, with a live
    // owned-heap temporary (`u`): the raise exit path must drop it (no leak, no
    // double free — the returned-value clone never happened) and surface the
    // interpreter's exact error.
    let min = "#[jit(always)]
        fn f(s: str, d: i64) -> str { let u = s.to_upper(); let n = 10 / d; u }
        fn main() { std::io::println(\"{}\", f(\"hello\", 0)); }";
    let jit_err = run(min).unwrap_err();
    let interp = "fn f(s: str, d: i64) -> str { let u = s.to_upper(); let n = 10 / d; u }
        fn main() { std::io::println(\"{}\", f(\"hello\", 0)); }";
    assert_eq!(Err(jit_err), run(interp));
}

#[cfg(feature = "jit")]
#[test]
fn jit_runs_compiled_int_casts() {
    // An `as` between integer widths compiles to a checked native conversion:
    // narrowing (`i64 as i32`), a narrow→widen round trip (`(n as u8) as i64`),
    // and casts inside a loop. In-range values round-trip exactly.
    let src = "
        #[jit(always)]
        fn narrow(n: i64) -> i32 { n as i32 }
        #[jit(always)]
        fn roundtrip(n: i64) -> i64 { (n as u8) as i64 }
        #[jit(always)]
        fn sum_bytes(n: i64) -> i64 {
            let total = 0;
            let i = 0;
            while i < n {
                total = total + ((i % 256) as u8) as i64;
                i = i + 1;
            }
            total
        }
        fn main() {
            std::io::println(\"{} {} {}\", narrow(300), roundtrip(70), sum_bytes(10));
        }";
    let (out, vm) = run_and_vm(src);
    assert_eq!(out, Ok("300 70 45\n".into())); // sum 0..9 = 45
    assert!(
        any_compiled(&vm),
        "the cast functions should run as native JIT code"
    );
}

#[cfg(feature = "jit")]
#[test]
fn jit_cast_out_of_range_matches_interpreter() {
    // An out-of-range `as` raises the interpreter's exact error from native
    // code — including the distinct `isize`/`usize` type names.
    let cast = |decorate: &str, val: &str, ty: &str| {
        format!(
            "{decorate} fn f() -> {ty} {{ let n: i64 = {val}; n as {ty} }}
             fn main() {{ std::io::println(\"{{}}\", f()); }}"
        )
    };
    for (val, ty) in [
        ("300", "u8"),
        ("256", "u8"),
        ("0 - 1", "u64"),
        ("0 - 1", "usize"),
        ("0 - 200", "i8"),
    ] {
        let jit = run(&cast("#[jit(always)]", val, ty));
        assert!(jit.is_err(), "{val} as {ty} should raise");
        assert_eq!(jit, run(&cast("", val, ty)), "{val} as {ty}");
    }

    // A `u64` source larger than `i64::MAX` (built by arithmetic, since the
    // literal wouldn't fit): the i128 range check is what catches it — a 64-bit
    // check would wrap it to a negative and wrongly accept the cast.
    let huge = |decorate: &str, ty: &str| {
        format!(
            "{decorate} fn f() -> {ty} {{
                 let big: u64 = 9223372036854775807 as u64; let n: u64 = big + big; n as {ty}
             }}
             fn main() {{ std::io::println(\"{{}}\", f()); }}"
        )
    };
    for ty in ["i64", "u8"] {
        let jit = run(&huge("#[jit(always)]", ty));
        assert!(jit.is_err(), "huge u64 as {ty} should raise");
        assert_eq!(jit, run(&huge("", ty)), "huge u64 as {ty}");
    }
}

#[cfg(feature = "jit")]
#[test]
fn jit_int_to_float_cast_falls_back() {
    // `n as f64` is not a converter in xur — it raises. The JIT must bail on it
    // (not compile a bogus conversion) and let the interpreter produce the error.
    let jit = "#[jit(always)] fn f(n: i64) -> f64 { n as f64 }
        fn main() { std::io::println(\"{}\", f(5)); }";
    let interp = "fn f(n: i64) -> f64 { n as f64 }
        fn main() { std::io::println(\"{}\", f(5)); }";
    assert!(run(jit).is_err());
    assert_eq!(run(jit), run(interp));
}

#[cfg(feature = "jit")]
#[test]
fn jit_runs_compiled_heap_operators() {
    // Binary operators on heap operands dispatch to the VM: string `+`
    // (an owned heap result), a chain through a method, and comparisons
    // (a native bool result).
    let src = "
        #[jit(always)]
        fn cat(a: str, b: str) -> str { a + b }
        #[jit(always)]
        fn cat_len(a: str, b: str) -> i64 { (a + b).len() }
        #[jit(always)]
        fn less(a: str, b: str) -> bool { a < b }
        fn main() {
            std::io::println(\"{} {} {}\", cat(\"foo\", \"bar\"), cat_len(\"foo\", \"bar\"), less(\"apple\", \"banana\"));
        }";
    let (out, vm) = run_and_vm(src);
    assert_eq!(out, Ok("foobar 6 true\n".into()));
    assert!(
        any_compiled(&vm),
        "the heap-operator functions should run as native JIT code"
    );
}

#[cfg(feature = "jit")]
#[test]
fn jit_heap_comparison_compares_contents_not_pointers() {
    // Regression: a heap `==`/`<` in a branch condition (`if a == b`) must
    // compare the string *contents*, not the operand register pointers. The two
    // arguments here are distinct heap objects with equal content, so a pointer
    // comparison would wrongly return false.
    let src = "#[jit(always)]
        fn eq(a: str, b: str) -> bool { if a == b { true } else { false } }
        fn main() {
            let built = \"a\".to_upper().to_lower() + \"b\"; // a distinct \"ab\"
            std::io::println(\"{} {}\", eq(\"ab\", built), eq(\"hi\", \"bye\"));
        }";
    assert_eq!(run(src), Ok("true false\n".into()));
}

#[cfg(feature = "jit")]
#[test]
fn jit_heap_binary_raise_matches_interpreter() {
    // An unsupported heap operator (`str - str`) dispatches to the VM, which
    // raises its exact error; the JIT must surface it identically.
    let jit = "#[jit(always)] fn f(a: str, b: str) -> str { a - b }
        fn main() { std::io::println(\"{}\", f(\"x\", \"y\")); }";
    let interp = "fn f(a: str, b: str) -> str { a - b }
        fn main() { std::io::println(\"{}\", f(\"x\", \"y\")); }";
    assert!(run(jit).is_err());
    assert_eq!(run(jit), run(interp));
}

#[cfg(feature = "jit")]
#[test]
fn jit_runs_compiled_field_reads() {
    // A field read dispatches to `Interp::field`: a numeric field is a native
    // result, a string field an owned heap result (and can chain into a method).
    let src = "
        struct Point { x: i64 y: i64 }
        struct Named { label: str n: i64 }
        #[jit(always)]
        fn sum(p: Point) -> i64 { p.x + p.y }
        #[jit(always)]
        fn label(nm: Named) -> str { nm.label }
        #[jit(always)]
        fn label_len(nm: Named) -> i64 { nm.label.len() }
        fn main() {
            let p = Point { x: 10, y: 32 };
            let nm = Named { label: \"hello\", n: 7 };
            std::io::println(\"{} {} {}\", sum(p), label(nm), label_len(nm));
        }";
    let (out, vm) = run_and_vm(src);
    assert_eq!(out, Ok("42 hello 5\n".into()));
    assert!(
        any_compiled(&vm),
        "the field-reading functions should run as native JIT code"
    );
}

#[cfg(feature = "jit")]
#[test]
fn jit_field_read_in_a_loop() {
    // A heap field read every iteration reuses one spill slot (the owned clone's
    // store drops the previous value); the final live value drops on return.
    let src = "
        struct Named { label: str n: i64 }
        #[jit(always)]
        fn total(nm: Named, k: i64) -> i64 {
            let total = 0;
            let i = 0;
            while i < k {
                let s = nm.label;
                total = total + s.len();
                i = i + 1;
            }
            total
        }
        fn main() {
            let nm = Named { label: \"abcd\", n: 0 };
            std::io::println(\"{}\", total(nm, 1000));
        }";
    let (out, vm) = run_and_vm(src);
    assert_eq!(out, Ok("4000\n".into())); // 1000 * len("abcd")
    assert!(any_compiled(&vm));
}

#[cfg(feature = "jit")]
#[test]
fn jit_runs_compiled_index_reads() {
    // An index read (by a native integer) dispatches to the VM's `index`: a
    // `[i64]` element is a native result, a `[str]` element an owned heap
    // result. (A range-slice index drags in an unsupported `Range` construction,
    // so those functions still fall back — not exercised here.)
    let src = "
        #[jit(always)]
        fn nth(xs: [i64], i: i64) -> i64 { xs[i] }
        #[jit(always)]
        fn word(xs: [str], i: i64) -> str { xs[i] }
        fn main() {
            let xs = [10, 20, 30];
            let ws = [\"a\", \"bb\", \"ccc\"];
            std::io::println(\"{} {} {}\", nth(xs, 0), nth(xs, 2), word(ws, 1));
        }";
    let (out, vm) = run_and_vm(src);
    assert_eq!(out, Ok("10 30 bb\n".into()));
    assert!(
        any_compiled(&vm),
        "the index-reading functions should run as native JIT code"
    );
}

#[cfg(feature = "jit")]
#[test]
fn jit_index_out_of_range_matches_interpreter() {
    // An out-of-range index dispatches to the VM, which raises its exact error.
    let jit = "#[jit(always)] fn nth(xs: [i64], i: i64) -> i64 { xs[i] }
        fn main() { let xs = [1, 2]; std::io::println(\"{}\", nth(xs, 9)); }";
    let interp = "fn nth(xs: [i64], i: i64) -> i64 { xs[i] }
        fn main() { let xs = [1, 2]; std::io::println(\"{}\", nth(xs, 9)); }";
    assert!(run(jit).is_err());
    assert_eq!(run(jit), run(interp));
}

#[cfg(feature = "jit")]
#[test]
fn jit_index_heap_element_in_a_loop() {
    // A heap element (a `[str]` element) read every iteration reuses one spill
    // slot; the store drops the previous value and the final one drops on
    // return.
    let src = "#[jit(always)]
        fn count(xs: [str], k: i64) -> i64 {
            let total = 0;
            let i = 0;
            while i < k {
                let piece = xs[0];
                total = total + piece.len();
                i = i + 1;
            }
            total
        }
        fn main() { let xs = [\"abcd\", \"e\"]; std::io::println(\"{}\", count(xs, 1000)); }";
    let (out, vm) = run_and_vm(src);
    assert_eq!(out, Ok("4000\n".into())); // 1000 * len("abcd")
    assert!(any_compiled(&vm));
}

#[cfg(feature = "jit")]
#[test]
fn jit_runs_compiled_index_assignment() {
    // `xs[i] = v` dispatches to the VM's `set_index`; the list mutates through
    // its shared `Arc`, so the change is visible to the caller afterwards.
    let src = "
        #[jit(always)]
        fn setit(xs: [i64], i: i64, v: i64) { xs[i] = v }
        fn main() {
            let xs = [1, 2, 3];
            setit(xs, 1, 99);
            std::io::println(\"{} {} {}\", xs[0], xs[1], xs[2]);
        }";
    let (out, vm) = run_and_vm(src);
    assert_eq!(out, Ok("1 99 3\n".into()));
    assert!(
        any_compiled(&vm),
        "the index-assigning function should run as native JIT code"
    );
}

#[cfg(feature = "jit")]
#[test]
fn jit_index_assignment_out_of_range_matches_interpreter() {
    // An out-of-range assignment dispatches to the VM, which raises its error.
    let jit = "#[jit(always)] fn setit(xs: [i64], i: i64, v: i64) { xs[i] = v }
        fn main() { let xs = [1, 2]; setit(xs, 9, 0); }";
    let interp = "fn setit(xs: [i64], i: i64, v: i64) { xs[i] = v }
        fn main() { let xs = [1, 2]; setit(xs, 9, 0); }";
    assert!(run(jit).is_err());
    assert_eq!(run(jit), run(interp));
}

#[cfg(feature = "jit")]
#[test]
fn jit_runs_compiled_collection_literals() {
    // List/tuple/map literals build an owned heap value from marshalled item
    // cells (a nested heap element — a `[str]` — included), dispatched to the
    // VM's constructors.
    let src = "
        #[jit(always)]
        fn mklist(a: i64, b: i64) -> [i64] { [a, b, a + b] }
        #[jit(always)]
        fn mkwords() -> [str] { [\"x\", \"y\"] }
        #[jit(always)]
        fn mkmap(v: i64) -> map { let m = #{ \"a\": v }; m } // single entry: stable display
        #[jit(always)]
        fn mkempty() -> [i64] { [] }
        fn main() {
            std::io::println(\"{} {} {} {}\", mklist(3, 4), mkwords(), mkmap(1), mkempty());
        }";
    let (out, vm) = run_and_vm(src);
    assert_eq!(out, Ok("[3, 4, 7] [\"x\", \"y\"] #{\"a\": 1} []\n".into()));
    assert!(
        any_compiled(&vm),
        "the literal-building functions should run as native JIT code"
    );
}

#[cfg(feature = "jit")]
#[test]
fn jit_map_literal_bad_key_matches_interpreter() {
    // A map literal with an unhashable (float) key raises; the VM builds it, so
    // the JIT must surface the exact same error.
    let jit = "#[jit(always)] fn f() -> map { let m = #{ 1.5: 1 }; m }
        fn main() { std::io::println(\"{}\", f()); }";
    let interp = "fn f() -> map { let m = #{ 1.5: 1 }; m }
        fn main() { std::io::println(\"{}\", f()); }";
    assert!(run(jit).is_err());
    assert_eq!(run(jit), run(interp));
}

#[cfg(feature = "jit")]
#[test]
fn jit_list_literal_in_a_loop() {
    // A list literal built every iteration reuses one spill slot; the store
    // drops the previous list and the final one drops on return.
    let src = "#[jit(always)]
        fn total(k: i64) -> i64 {
            let sum = 0;
            let i = 0;
            while i < k {
                let xs = [i, i + 1, i + 2];
                sum = sum + xs.len();
                i = i + 1;
            }
            sum
        }
        fn main() { std::io::println(\"{}\", total(1000)); }";
    let (out, vm) = run_and_vm(src);
    assert_eq!(out, Ok("3000\n".into())); // 1000 * len == 3
    assert!(any_compiled(&vm));
}

#[cfg(feature = "jit")]
#[test]
fn jit_runs_compiled_field_assignment() {
    // `base.field = value` dispatches to `set_field` and stores the updated
    // struct into the dst's slot. For an in-place mutation of a struct *param*
    // (dst == base), the param is promoted to a slot clone-initialised at entry
    // — so the function mutates its own by-value copy and the caller's struct is
    // unchanged, exactly as in the interpreter. A string field value is a heap
    // value marshalled across.
    let src = "
        struct Point { x: i64 y: i64 }
        struct Named { label: str n: i64 }
        #[jit(always)]
        fn bump(p: Point) -> i64 { p.x = p.x + 100; p.x + p.y }
        #[jit(always)]
        fn relabel(nm: Named) -> str { nm.label = \"new\"; nm.label }
        fn main() {
            let p = Point { x: 1, y: 2 };
            let r = bump(p);
            let nm = Named { label: \"old\", n: 5 };
            // `p.x` is still 1: `bump` mutated its own copy (structs are by-value).
            std::io::println(\"{} {} {}\", r, p.x, relabel(nm));
        }";
    let (out, vm) = run_and_vm(src);
    assert_eq!(out, Ok("103 1 new\n".into()));
    assert!(
        any_compiled(&vm),
        "the field-assigning functions should run as native JIT code"
    );
}

#[cfg(feature = "jit")]
#[test]
fn jit_field_assignment_in_a_loop() {
    // Repeatedly reassigning a struct field reuses the promoted param's one
    // slot: each `set_field` store drops the previous struct, the final one
    // drops on return.
    let src = "
        struct Acc { total: i64 }
        #[jit(always)]
        fn run(a: Acc, k: i64) -> i64 {
            let i = 0;
            while i < k {
                a.total = a.total + i;
                i = i + 1;
            }
            a.total
        }
        fn main() { let a = Acc { total: 0 }; std::io::println(\"{}\", run(a, 1000)); }";
    let (out, vm) = run_and_vm(src);
    assert_eq!(out, Ok("499500\n".into())); // sum 0..1000
    assert!(any_compiled(&vm));
}

#[cfg(feature = "jit")]
#[test]
fn jit_runs_compiled_bytes_literals() {
    // A bytes literal is an owned heap value built by emitting its bytes as
    // immediate stores into a stack buffer the VM copies out (including
    // non-printable bytes and the empty literal).
    let src = "
        #[jit(always)]
        fn lit() -> bytes { b\"hi\" }
        #[jit(always)]
        fn blen() -> i64 { b\"abc\\x00\\xff\".len() }
        #[jit(always)]
        fn empty() -> bytes { b\"\" }
        fn main() {
            std::io::println(\"{} {} {}\", lit(), blen(), empty());
        }";
    let (out, vm) = run_and_vm(src);
    assert_eq!(out, Ok("b\"hi\" 5 b\"\"\n".into()));
    assert!(
        any_compiled(&vm),
        "the bytes-literal functions should run as native JIT code"
    );
}

#[cfg(feature = "jit")]
#[test]
fn jit_runs_compiled_collection_loops() {
    // A `for x in <collection>` (not an integer range) builds a heap iterator
    // into an owned slot; each `Next` advances it, binding the item (native or
    // heap). Covers a native item (sum of ints), a heap item (string concat),
    // an unused heap item (char count), and a native item from bytes.
    let src = "
        #[jit(always)]
        fn sum(xs: [i64]) -> i64 { let t = 0; for x in xs { t = t + x; } t }
        #[jit(always)]
        fn joined(xs: [str]) -> str { let o = \"\"; for s in xs { o = o + s; } o }
        #[jit(always)]
        fn nchars(s: str) -> i64 { let n = 0; for _c in s { n = n + 1; } n }
        #[jit(always)]
        fn sumb(b: bytes) -> i64 { let t = 0; for x in b { t = t + x; } t }
        fn main() {
            std::io::println(\"{} {} {} {}\",
                sum([1, 2, 3, 4, 5]), joined([\"a\", \"b\", \"c\"]),
                nchars(\"hello\"), sumb(b\"\\x01\\x02\\x03\"));
        }";
    let (out, vm) = run_and_vm(src);
    assert_eq!(out, Ok("15 abc 5 6\n".into()));
    assert!(
        any_compiled(&vm),
        "the collection-loop functions should run as native JIT code"
    );
}

#[cfg(feature = "jit")]
#[test]
fn jit_nested_collection_loops() {
    // Two iterators live at once (an outer and an inner), each in its own slot.
    let src = "#[jit(always)]
        fn pairs(xs: [i64], ys: [i64]) -> i64 {
            let total = 0;
            for x in xs {
                for y in ys {
                    total = total + x * y;
                }
            }
            total
        }
        fn main() { std::io::println(\"{}\", pairs([1, 2, 3], [10, 20])); }";
    // (1+2+3) * (10+20) = 6 * 30 = 180.
    let (out, vm) = run_and_vm(src);
    assert_eq!(out, Ok("180\n".into()));
    assert!(any_compiled(&vm));
}

#[cfg(feature = "jit")]
#[test]
fn jit_collection_loop_non_iterable_matches_interpreter() {
    // Iterating a non-iterable raises the same error as the interpreter. The
    // attribute stays on the first line so the sources share line numbers.
    let jit = "#[jit(always)] fn f(n: i64) -> i64 { let t = 0; for x in n { t = t + x; } t }
        fn main() { std::io::println(\"{}\", f(5)); }";
    let interp = "fn f(n: i64) -> i64 { let t = 0; for x in n { t = t + x; } t }
        fn main() { std::io::println(\"{}\", f(5)); }";
    assert!(run(jit).is_err());
    assert_eq!(run(jit), run(interp));
}

#[cfg(feature = "jit")]
#[test]
fn jit_runs_compiled_dynamic_calls() {
    // A dynamic call `callee(args)` — the callee is a fn value (a parameter) or
    // a local closure. The caller stays JIT'd; the callee runs via the VM's
    // `call_value`. Covers a native result, a nested call, a local closure, and
    // a heap result.
    let src = "
        #[jit(always)]
        fn apply(f: fn(i64) -> i64, x: i64) -> i64 { f(x) }
        #[jit(always)]
        fn twice(f: fn(i64) -> i64, x: i64) -> i64 { f(f(x)) }
        #[jit(always)]
        fn local() -> i64 { let g = |x| x + 10; g(5) }
        #[jit(always)]
        fn tag(f: fn(str) -> str, s: str) -> str { f(s) }
        fn inc(n: i64) -> i64 { n + 1 }
        fn shout(s: str) -> str { s + \"!\" }
        fn main() {
            std::io::println(\"{} {} {} {}\",
                apply(inc, 41), twice(inc, 10), local(), tag(shout, \"hi\"));
        }";
    let (out, vm) = run_and_vm(src);
    assert_eq!(out, Ok("42 12 15 hi!\n".into()));
    assert!(
        any_compiled(&vm),
        "the dynamic-call functions should run as native JIT code"
    );
}

#[cfg(feature = "jit")]
#[test]
fn jit_dynamic_call_raise_matches_interpreter() {
    // When the callee raises (here a runtime divide-by-zero), the dynamic-call
    // trampoline propagates the error exactly as the interpreter does. The
    // attribute stays on the first line so the two sources share line numbers.
    let jit = "#[jit(always)] fn apply(f: fn(i64) -> i64, x: i64) -> i64 { f(x) }
        fn boom(n: i64) -> i64 { n / (n - n) }
        fn main() { std::io::println(\"{}\", apply(boom, 1)); }";
    let interp = "fn apply(f: fn(i64) -> i64, x: i64) -> i64 { f(x) }
        fn boom(n: i64) -> i64 { n / (n - n) }
        fn main() { std::io::println(\"{}\", apply(boom, 1)); }";
    assert!(run(jit).is_err());
    assert_eq!(run(jit), run(interp));
}

#[cfg(feature = "jit")]
#[test]
fn jit_dynamic_call_in_a_loop() {
    // A fn value called every iteration; the native i64 result accumulates.
    let src = "#[jit(always)]
        fn sum_apply(f: fn(i64) -> i64, n: i64) -> i64 {
            let total = 0;
            let i = 0;
            while i < n {
                total = total + f(i);
                i = i + 1;
            }
            total
        }
        fn dbl(n: i64) -> i64 { n * 2 }
        fn main() { std::io::println(\"{}\", sum_apply(dbl, 1000)); }";
    // sum of 2*i for i in 0..1000 = 2 * (999*1000/2) = 999000.
    let (out, vm) = run_and_vm(src);
    assert_eq!(out, Ok("999000\n".into()));
    assert!(any_compiled(&vm));
}

#[cfg(feature = "jit")]
#[test]
fn jit_runs_compiled_range_slices() {
    // A range used as a slice bound (`s[a..b]`) builds a `Value::range` into an
    // owned slot; the existing `Index` helper slices. Covers a string, a list,
    // open-ended and inclusive bounds, and dynamic (register) bounds.
    let src = "
        #[jit(always)]
        fn s_mid(s: str) -> str { s[1..3] }
        #[jit(always)]
        fn l_from(xs: [i64]) -> [i64] { xs[2..] }
        #[jit(always)]
        fn l_incl(xs: [i64]) -> [i64] { xs[1..=3] }
        #[jit(always)]
        fn l_dyn(xs: [i64], a: i64, b: i64) -> [i64] { xs[a..b] }
        fn main() {
            std::io::println(\"{} {} {} {}\",
                s_mid(\"hello\"),
                l_from([10, 20, 30, 40, 50]),
                l_incl([10, 20, 30, 40, 50]),
                l_dyn([10, 20, 30, 40, 50], 1, 4));
        }";
    let (out, vm) = run_and_vm(src);
    assert_eq!(
        out,
        Ok("el [30, 40, 50] [20, 30, 40] [20, 30, 40]\n".into())
    );
    assert!(
        any_compiled(&vm),
        "the range-slice functions should run as native JIT code"
    );
}

#[cfg(feature = "jit")]
#[test]
fn jit_range_slice_out_of_range_matches_interpreter() {
    // An out-of-range slice raises the same error as the interpreter (the bound
    // check lives in `ops::index`/`slice`, which both paths call).
    let jit = "#[jit(always)]
        fn f(xs: [i64]) -> [i64] { xs[1..9] }
        fn main() { std::io::println(\"{}\", f([1, 2, 3])); }";
    let interp = "fn f(xs: [i64]) -> [i64] { xs[1..9] }
        fn main() { std::io::println(\"{}\", f([1, 2, 3])); }";
    assert_eq!(run(jit), run(interp));
    assert!(run(jit).is_err());
}

#[cfg(feature = "jit")]
#[test]
fn jit_range_slice_in_a_loop() {
    // A slice built every iteration reuses one range slot and one list slot;
    // each store drops the previous value and the last drops on return.
    let src = "#[jit(always)]
        fn sum_tails(xs: [i64], n: i64) -> i64 {
            let total = 0;
            let i = 0;
            while i < n {
                total = total + xs[1..3].len();
                i = i + 1;
            }
            total
        }
        fn main() { std::io::println(\"{}\", sum_tails([10, 20, 30, 40], 1000)); }";
    let (out, vm) = run_and_vm(src);
    assert_eq!(out, Ok("2000\n".into())); // 1000 * 2
    assert!(any_compiled(&vm));
}

#[cfg(feature = "jit")]
#[test]
fn jit_runs_compiled_closures() {
    // A closure is an owned heap value: its captures are marshalled as
    // trampoline cells and the VM builds a `Value::closure` from the current
    // function's `closures[idx]`. Passed to a method (here `filter`), the body
    // runs interpreted — but building the closure stays native.
    let src = "
        #[jit(always)]
        fn evens(xs: [i64]) -> [i64] { xs.filter(|x| x % 2 == 0) }
        #[jit(always)]
        fn above(xs: [i64], t: i64) -> [i64] { xs.filter(|x| x > t) }
        fn main() {
            std::io::println(\"{}\", evens([1, 2, 3, 4, 5, 6]));
            std::io::println(\"{}\", above([1, 5, 2, 9, 3], 3));
        }";
    let (out, vm) = run_and_vm(src);
    assert_eq!(out, Ok("[2, 4, 6]\n[5, 9]\n".into()));
    assert!(
        any_compiled(&vm),
        "the closure-building functions should run as native JIT code"
    );
}

#[cfg(feature = "jit")]
#[test]
fn jit_closure_built_in_a_loop() {
    // A closure built every iteration reuses one spill slot; the store drops the
    // previous value and the final one drops on return. The capture (`hi`)
    // changes each iteration, so each closure sees its own captured value.
    let src = "#[jit(always)]
        fn count_below(xs: [i64], k: i64) -> i64 {
            let total = 0;
            let hi = 0;
            while hi < k {
                total = total + xs.filter(|x| x < hi).len();
                hi = hi + 1;
            }
            total
        }
        fn main() { std::io::println(\"{}\", count_below([0, 1, 2], 3)); }";
    // hi=0 → 0 below; hi=1 → {0}=1; hi=2 → {0,1}=2. Total 3.
    let (out, vm) = run_and_vm(src);
    assert_eq!(out, Ok("3\n".into()));
    assert!(any_compiled(&vm));
}

#[cfg(feature = "jit")]
#[test]
fn jit_bytes_literal_in_a_loop() {
    // A bytes literal built every iteration reuses one spill slot; the store
    // drops the previous value and the final one drops on return.
    let src = "#[jit(always)]
        fn total(k: i64) -> i64 {
            let sum = 0;
            let i = 0;
            while i < k {
                let b = b\"abcd\";
                sum = sum + b.len();
                i = i + 1;
            }
            sum
        }
        fn main() { std::io::println(\"{}\", total(1000)); }";
    let (out, vm) = run_and_vm(src);
    assert_eq!(out, Ok("4000\n".into())); // 1000 * 4
    assert!(any_compiled(&vm));
}

#[cfg(feature = "jit")]
#[test]
fn jit_heap_concat_in_a_loop() {
    // An owned heap value produced by `+` every iteration reuses one spill slot,
    // so the store must drop the previous value (no leak / double free), and the
    // final live value is dropped on return.
    let src = "#[jit(always)]
        fn repeat_len(s: str, n: i64) -> i64 {
            let total = 0;
            let i = 0;
            while i < n {
                let joined = s + \"!\";
                total = total + joined.len();
                i = i + 1;
            }
            total
        }
        fn main() { std::io::println(\"{}\", repeat_len(\"hi\", 1000)); }";
    let (out, vm) = run_and_vm(src);
    assert_eq!(out, Ok("3000\n".into())); // 1000 * len("hi!")
    assert!(any_compiled(&vm));
}

#[cfg(feature = "jit")]
#[test]
fn jit_method_raise_matches_interpreter() {
    // `Int::abs` dispatches through the method trampoline (it isn't an inline
    // intrinsic because it raises on `i64::MIN`). A normal value computes
    // natively; `i64::MIN` must raise with the interpreter's exact error.
    let ok = "#[jit(always)] fn f(n: i64) -> i64 { n.abs() } fn main() { std::io::println(\"{}\", f(0 - 5)); }";
    assert_eq!(run(ok), Ok("5\n".into()));

    let min = "#[jit(always)]
        fn f(n: i64) -> i64 { n.abs() }
        fn main() { std::io::println(\"{}\", f(-9223372036854775807 - 1)); }";
    let jit_err = run(min).unwrap_err();
    // The same source, interpreted, must raise the identical message.
    let interp = "fn f(n: i64) -> i64 { n.abs() }
        fn main() { std::io::println(\"{}\", f(-9223372036854775807 - 1)); }";
    assert_eq!(Err(jit_err), run(interp));
}

#[cfg(feature = "jit")]
#[test]
fn jit_float_to_int_matches_rust_as() {
    // `to_int` is Rust `x as i64`: truncate toward zero, saturate out of range,
    // NaN -> 0 (Cranelift `fcvt_to_sint_sat`).
    let prog = |v: &str| {
        format!(
            "#[jit(always)] fn f(x: f64) -> i64 {{ x.to_int() }} \
             fn main() {{ std::io::println(\"{{}}\", f({v})); }}"
        )
    };
    assert_eq!(run(&prog("3.9")), Ok("3\n".into()));
    assert_eq!(run(&prog("-3.9")), Ok("-3\n".into()));
    // 1e20 > i64::MAX, so `to_int` saturates (xur has no exponent literals).
    assert_eq!(
        run(&prog("100000000000000000000.0")),
        Ok(format!("{}\n", i64::MAX))
    );
    assert_eq!(
        run(&prog("0.0 - 100000000000000000000.0")),
        Ok(format!("{}\n", i64::MIN))
    );
    let nan = "#[jit(always)] fn f(x: f64) -> i64 { x.to_int() } \
               fn main() { let z = 0.0; std::io::println(\"{}\", f(z / z)); }";
    assert_eq!(run(nan), Ok("0\n".into()));
}

#[cfg(feature = "jit")]
#[test]
fn jit_float_round_is_half_away_from_zero() {
    // Matches the `Float::round` builtin (Rust `f64::round`), NOT Cranelift's
    // `nearest` (which rounds half to even: 2.5 -> 2).
    let prog = |v: &str| {
        format!(
            "#[jit(always)] fn f(x: f64) -> f64 {{ x.round() }} \
             fn main() {{ std::io::println(\"{{}}\", f({v})); }}"
        )
    };
    assert_eq!(run(&prog("2.5")), Ok("3\n".into()));
    assert_eq!(run(&prog("3.5")), Ok("4\n".into()));
    assert_eq!(run(&prog("-2.5")), Ok("-3\n".into()));
}

#[cfg(feature = "jit")]
#[test]
fn jit_int_abs_compiles_via_trampoline_and_is_correct() {
    // `Int::abs` isn't a kernel intrinsic (it raises on overflow), but it still
    // compiles through the general method trampoline, which dispatches to the VM
    // (so the VM handles the `i64::MIN` raise). The compiled result must match
    // the interpreter.
    let src = "
        #[jit(always)]
        fn f(n: i64) -> i64 { n.abs() }
        fn main() { let neg = 0 - 5; std::io::println(\"{}\", f(neg)); }";
    let (out, vm) = run_and_vm(src);
    assert_eq!(out, Ok("5\n".into()));
    assert!(
        compiled_fn(&vm, "f"),
        "n.abs() compiles via the method trampoline"
    );
}

#[cfg(feature = "jit")]
#[test]
fn jit_runs_compiled_float_remainder() {
    // Float `%` compiles to a helper (no native frem). The result takes the
    // sign of the dividend (Rust `%`), and `% 0.0` is NaN — not a raise, unlike
    // integer `% 0`.
    let prog = |a: &str, b: &str| {
        format!(
            "#[jit(always)] fn f(a: f64, b: f64) -> f64 {{ a % b }} \
             fn main() {{ std::io::println(\"{{}}\", f({a}, {b})); }}"
        )
    };
    let (out, vm) = run_and_vm(&prog("5.5", "2.0"));
    assert_eq!(out, Ok("1.5\n".into()));
    assert_eq!(run(&prog("0.0 - 5.5", "2.0")), Ok("-1.5\n".into()));
    assert!(run(&prog("5.5", "0.0")).is_ok()); // NaN, not an error
    assert!(any_compiled(&vm), "f should have run as native JIT code");
}

#[cfg(feature = "jit")]
#[test]
fn jit_runs_a_compiled_for_range_loop() {
    // `for i in 0..n` folds the heap iterator into a native counter.
    let src = "
        #[jit(always)]
        fn sum(n: i64) -> i64 {
            let s = 0;
            for i in 0..n { s = s + i; }
            s
        }
        fn main() { std::io::println(\"{}\", sum(100)); }";
    let (out, vm) = run_and_vm(src);
    assert_eq!(out, Ok("4950\n".into())); // 0 + 1 + ... + 99
    assert!(any_compiled(&vm), "sum should have run as native JIT code");
}

#[cfg(feature = "jit")]
#[test]
fn jit_for_range_inclusive_and_empty() {
    // Inclusive `0..=n` yields n too; empty and reversed ranges yield nothing.
    let incl = "#[jit(always)] fn f(n: i64) -> i64 { let s = 0; for i in 0..=n { s = s + i; } s } \
                fn main() { std::io::println(\"{}\", f(5)); }";
    assert_eq!(run(incl), Ok("15\n".into())); // 0+1+2+3+4+5
    let empty = "#[jit(always)] fn f() -> i64 { let s = 0; for i in 5..5 { s = s + i; } s } \
                 fn main() { std::io::println(\"{}\", f()); }";
    assert_eq!(run(empty), Ok("0\n".into()));
    let reversed = "#[jit(always)] fn f() -> i64 { let s = 0; for i in 5..3 { s = s + i; } s } \
                    fn main() { std::io::println(\"{}\", f()); }";
    assert_eq!(run(reversed), Ok("0\n".into()));
}

#[cfg(feature = "jit")]
#[test]
fn jit_for_range_with_break_and_continue() {
    // `break`/`continue` are plain jumps, so they compile inside a native loop.
    let src = "
        #[jit(always)]
        fn f(n: i64) -> i64 {
            let s = 0;
            for i in 0..n {
                if i == 3 { continue; }
                if i == 7 { break; }
                s = s + i;
            }
            s
        }
        fn main() { std::io::println(\"{}\", f(100)); }";
    assert_eq!(run(src), Ok("18\n".into())); // 0+1+2 + 4+5+6 (skip 3, stop at 7)
}

#[cfg(feature = "jit")]
#[test]
fn jit_runs_compiled_narrow_int_arithmetic() {
    // u32 multiply wraps at 2^32, matching the interpreter.
    let src = "
        #[jit(always)]
        fn f(a: u32, b: u32) -> u32 { a * b }
        fn main() { std::io::println(\"{}\", f(100000, 100000)); }";
    // 100000 * 100000 = 10_000_000_000 -> wraps mod 2^32 = 1410065408
    let (out, vm) = run_and_vm(src);
    assert_eq!(out, Ok("1410065408\n".into()));
    assert!(any_compiled(&vm), "f should have run as native JIT code");
}

#[cfg(feature = "jit")]
#[test]
fn jit_narrow_signed_vs_unsigned() {
    // u8 comparison is unsigned: 200 > 100.
    let gt = "#[jit(always)] fn f(a: u8, b: u8) -> i64 { if a > b { 1 } else { 0 } } \
              fn main() { std::io::println(\"{}\", f(200, 100)); }";
    assert_eq!(run(gt), Ok("1\n".into()));
    // i8 `>>` is arithmetic (sign-extends): -8 >> 1 = -4.
    let sar = "#[jit(always)] fn f(x: i8, n: i8) -> i8 { x >> n } \
               fn main() { std::io::println(\"{}\", f(-8, 1)); }";
    assert_eq!(run(sar), Ok("-4\n".into()));
    // u8 `>>` is logical: 200 >> 1 = 100.
    let shr = "#[jit(always)] fn f(x: u8, n: u8) -> u8 { x >> n } \
               fn main() { std::io::println(\"{}\", f(200, 1)); }";
    assert_eq!(run(shr), Ok("100\n".into()));
}

#[cfg(feature = "jit")]
#[test]
fn jit_usize_round_trips() {
    let src = "
        #[jit(always)]
        fn f(n: usize, m: usize) -> usize { n + m }
        fn main() { std::io::println(\"{}\", f(41, 1)); }";
    let (out, vm) = run_and_vm(src);
    assert_eq!(out, Ok("42\n".into()));
    assert!(any_compiled(&vm), "f should have run as native JIT code");
}

#[cfg(feature = "jit")]
#[test]
fn jit_bool_returning_function_boxes_a_bool() {
    // A `-> bool` function must box its result as `Value::Bool`, not an int, so
    // the caller can use it as a condition. (Regression: the JIT held a bool as
    // a 0/1 i64 and used to box it as an integer, which broke `if is_prime(n)`.)
    let src = "
        #[jit(always)]
        fn is_even(n: i64) -> bool { n % 2 == 0 }
        fn main() {
            let s = \"\";
            let i = 0;
            while i < 4 { s = s + (if is_even(i) { \"e\" } else { \"o\" }); i = i + 1; }
            std::io::println(\"{}\", s);
        }";
    let (out, vm) = run_and_vm(src);
    assert_eq!(out, Ok("eoeo\n".into()));
    assert!(
        any_compiled(&vm),
        "is_even should have run as native JIT code"
    );
}

#[cfg(feature = "jit")]
#[test]
fn jit_adaptive_compiles_a_hot_unannotated_function() {
    // No `#[jit]` attribute: calling it many times (past the hotness threshold)
    // should auto-compile it, so it lands in this VM's compiled-code table.
    let src = "
        fn hot(n: i64) -> i64 { n * n + 1 }
        fn main() {
            let acc = 0;
            let i = 0;
            while i < 500 { acc = acc + hot(i); i = i + 1; }
            std::io::println(\"{}\", acc);
        }";
    // sum i*i+1 for i in 0..499 = 41541750 + 500
    let (out, vm) = run_and_vm(src);
    assert_eq!(out, Ok("41542250\n".into()));
    assert!(
        any_compiled(&vm),
        "a function called 500x with no #[jit] should auto-compile and run native"
    );
}

#[cfg(feature = "jit")]
#[test]
fn jit_runs_compiled_f32_arithmetic() {
    // All-f32 arithmetic (a float literal would be f64, mixing types and
    // falling back, so the body uses only the f32 parameters).
    let src = "
        #[jit(always)]
        fn f(a: f32, b: f32) -> f32 { a * b + a }
        fn main() { std::io::println(\"{}\", f(2.0, 3.0)); }";
    let (out, vm) = run_and_vm(src);
    assert_eq!(out, Ok("8\n".into())); // 2*3 + 2
    assert!(any_compiled(&vm), "f should have run as native JIT code");
}

#[cfg(feature = "jit")]
#[test]
fn jit_narrow_int_divide_by_zero_raises() {
    // The zero-divisor guard works at narrow width too.
    let src = "#[jit(always)] fn f(a: u8, b: u8) -> u8 { a / b } \
               fn main() { std::io::println(\"{}\", f(10, 0)); }";
    assert_eq!(run(src), Err("attempt to divide by zero".into()));
}

#[cfg(feature = "jit")]
#[test]
fn jit_for_over_a_list_falls_back() {
    // Iterating a list isn't a native integer range, so the function isn't
    // compiled; it interprets and still computes correctly.
    let src = "
        #[jit(always)]
        fn f() -> i64 { let s = 0; for x in [10, 20, 30] { s = s + x; } s }
        fn main() { std::io::println(\"{}\", f()); }";
    assert_eq!(run(src), Ok("60\n".into()));
}

#[cfg(feature = "jit")]
#[test]
fn jit_deep_recursion_raises_instead_of_crashing() {
    // Infinite recursion in a compiled function must hit the depth guard and
    // raise, not overflow the real stack. Run on a program-sized stack (as a
    // real `xur` run would) so the guard, not the OS, is what stops it.
    let handle = std::thread::Builder::new()
        .stack_size(crate::THREAD_STACK_SIZE)
        .spawn(|| {
            let src = "
                #[jit(always)]
                fn boom(n: i64) -> i64 { boom(n + 1) }
                fn main() { std::io::println(\"{}\", boom(0)); }";
            run(src)
        })
        .unwrap();
    let result = handle.join().unwrap();
    assert!(
        matches!(&result, Err(e) if e.contains("nested more than")),
        "expected a depth-limit error, got {result:?}"
    );
}

#[test]
fn a_registered_attribute_parses_and_is_queryable() {
    use facet::Facet;
    use xur_resolve::{AttrTarget, AttributeKind, DefKind, Namespace, Res};
    use xur_span::Symbol;

    // An attribute type authored to match its syntax (name=value fields + a flag).
    #[derive(Facet, Debug, PartialEq)]
    struct Probe {
        level: u64,
        tag: String,
        fast: bool,
    }

    let registry = Arc::new(xur_std::registry());
    registry
        .module("std")
        .register_attribute::<Probe>("probe", AttributeKind::Fn);

    let src = "#[probe(level = 7, tag = \"x\", fast)] fn f() {}";
    let loader = MemoryFileLoader::new([("main.xur", src)]);
    let (program, diags) = Program::load(
        std::path::Path::new("main.xur"),
        Box::new(loader),
        Box::new(Arc::clone(&registry)),
        Some(xur_std::PRELUDE),
    )
    .unwrap();
    assert!(diags.is_empty(), "{diags:#?}");

    let resolutions = program.resolutions();
    let root = resolutions.module_defs[program.krate.root.0];
    let Some(Res::Def(DefKind::Fn, def)) =
        resolutions.lookup(root, Namespace::Value, Symbol::intern("f"))
    else {
        panic!("no fn f");
    };
    assert_eq!(
        resolutions.attribute::<Probe>(AttrTarget::Item(def), "probe"),
        Some(&Probe {
            level: 7,
            tag: "x".to_owned(),
            fast: true,
        })
    );
}

#[test]
fn inner_attribute_is_collected_on_the_module() {
    use xur_resolve::AttrTarget;
    use xur_runtime::DisableJit;

    let registry = Arc::new(xur_std::registry());
    let src = "#![disable_jit]\nfn main() {}";
    let loader = MemoryFileLoader::new([("main.xur", src)]);
    let (program, diags) = Program::load(
        std::path::Path::new("main.xur"),
        Box::new(loader),
        Box::new(Arc::clone(&registry)),
        Some(xur_std::PRELUDE),
    )
    .unwrap();
    assert!(diags.is_empty(), "{diags:#?}");

    let resolutions = program.resolutions();
    let root = resolutions.module_defs[program.krate.root.0];
    // The marker parses (zero-field struct) and is queryable on the module.
    assert!(
        resolutions
            .attribute::<DisableJit>(AttrTarget::Module(root), "disable_jit")
            .is_some()
    );
}

#[test]
fn unknown_inner_attribute_is_reported() {
    let registry = Arc::new(xur_std::registry());
    let src = "#![no_such_switch]\nfn main() {}";
    let loader = MemoryFileLoader::new([("main.xur", src)]);
    let (_program, diags) = Program::load(
        std::path::Path::new("main.xur"),
        Box::new(loader),
        Box::new(Arc::clone(&registry)),
        Some(xur_std::PRELUDE),
    )
    .unwrap();
    assert!(
        diags.iter().any(|d| d
            .message
            .contains("unknown top-level attribute `#![no_such_switch]`")),
        "{diags:#?}"
    );
}

/// A VM for `src`, to call its functions from the host.
fn vm(src: &str) -> Vm {
    let registry = Arc::new(xur_std::registry());
    let (program, diags) = Program::load(
        Path::new("main.xur"),
        Box::new(MemoryFileLoader::new([("main.xur", src)])),
        Box::new(Arc::clone(&registry)),
        Some(xur_std::PRELUDE),
    )
    .unwrap();
    assert!(diags.is_empty());
    Vm::new(program, registry, Box::new(Output::default()))
}

#[test]
fn call_fn_passes_arguments() {
    use xur_runtime::{Record, Value};
    use xur_span::Symbol;

    let vm = vm("struct Item { name: str, count: u8 }
        fn describe(item: Item, times: i64) -> str {
            std::fmt::format(\"{} x{}\", item.name, item.count * times)
        }
        fn fails() -> Result<(), str> { Err(\"nope\") }");
    // A record is checked against (and made into) the struct parameter.
    let item = Value::Record(Arc::new(Record::new(vec![
        (Symbol::intern("name"), Value::str("apple")),
        (Symbol::intern("count"), Value::int(3)),
    ])));
    let out = vm
        .call_fn("describe", vec![item, Value::int(2)])
        .unwrap()
        .unwrap();
    assert_eq!(out, Value::str("apple x6"));

    // The wrong number of arguments, a value of the wrong type, or no such
    // function.
    assert!(
        vm.call_fn("describe", vec![Value::int(1)])
            .unwrap()
            .is_err()
    );
    let wrong = vm.call_fn("describe", vec![Value::str("x"), Value::int(1)]);
    assert!(wrong.unwrap().is_err());
    assert!(vm.call_fn("missing", vec![]).is_none());

    // A returned Err is an error, as for main.
    let err = vm.call_fn("fails", vec![]).unwrap().unwrap_err();
    assert!(err.into_message().contains("fails returned an error"));
}

#[test]
fn registered_attributes_take_plain_literals_and_lists_on_fields() {
    use facet::Facet;
    use xur_resolve::{AttrTarget, AttributeKind, DefKind, Namespace, Res};
    use xur_span::Symbol;

    // `#[range(0, 100)]`, `#[range(0.5, 2, step = 0.5)]`: plain literals fill
    // fields in order; a whole number is fine for a float.
    #[derive(Facet, Debug, PartialEq)]
    struct Range {
        min: f64,
        max: f64,
        step: Option<f64>,
    }
    // `#[choices("a", "b")]`: a list field takes the rest.
    #[derive(Facet, Debug, PartialEq)]
    struct Choices {
        values: Vec<String>,
    }

    let registry = Arc::new(xur_std::registry());
    registry
        .module("std")
        .register_attribute::<Range>("range", AttributeKind::Field)
        .register_attribute::<Choices>("choices", AttributeKind::Field);

    let src = "struct S {
            #[range(0, 100)] a: i64,
            b: i64,
            #[range(0.5, 2, step = 0.5)] #[choices(\"x\", \"y\")] c: f64,
        }";
    let (program, diags) = Program::load(
        Path::new("main.xur"),
        Box::new(MemoryFileLoader::new([("main.xur", src)])),
        Box::new(Arc::clone(&registry)),
        Some(xur_std::PRELUDE),
    )
    .unwrap();
    assert!(diags.is_empty(), "{diags:#?}");
    let resolutions = program.resolutions();
    let root = resolutions.module_defs[program.krate.root.0];
    let Some(Res::Def(DefKind::Struct, def)) =
        resolutions.lookup(root, Namespace::Type, Symbol::intern("S"))
    else {
        panic!("no struct S");
    };
    let range = |i| resolutions.attribute::<Range>(AttrTarget::Field(def, i), "range");
    assert_eq!(
        range(0),
        Some(&Range {
            min: 0.0,
            max: 100.0,
            step: None
        })
    );
    assert_eq!(range(1), None);
    assert_eq!(
        range(2),
        Some(&Range {
            min: 0.5,
            max: 2.0,
            step: Some(0.5)
        })
    );
    assert_eq!(
        resolutions.attribute::<Choices>(AttrTarget::Field(def, 2), "choices"),
        Some(&Choices {
            values: vec!["x".into(), "y".into()]
        })
    );

    // Too many literals is an error at the attribute.
    let (_, diags) = Program::load(
        Path::new("main.xur"),
        Box::new(MemoryFileLoader::new([(
            "main.xur",
            "struct T { #[range(1, 2, 3, 4)] a: i64 }",
        )])),
        Box::new(Arc::clone(&registry)),
        Some(xur_std::PRELUDE),
    )
    .unwrap();
    assert!(
        diags
            .iter()
            .any(|d| d.message.contains("invalid `#[range]`: too many arguments")),
        "{diags:#?}"
    );
}

#[test]
fn one_method_call_site_dispatches_on_each_receiver_type() {
    // The same `x.size()` call site sees several receiver types in turn, so
    // each one must get its own target, both the first time and once cached.
    let src = "
        struct Bag { n: i64 }
        struct Pair { a: i64, b: i64 }
        enum Shape { Circle(i64)  Square(i64) }
        impl Bag { fn size(self) -> i64 { self.n } }
        impl Pair { fn size(self) -> i64 { self.a + self.b } }
        impl Shape {
            fn size(self) -> i64 {
                match self {
                    Shape::Circle(r) => r * 3,
                    Shape::Square(s) => s * s,
                }
            }
        }
        fn main() {
            let things = [Bag { n: 1 }, Pair { a: 2, b: 3 }, Shape::Circle(2), Shape::Square(4)];
            let round = 0;
            while round < 3 {
                let out = [];
                for x in things { out.push(x.size()); }
                std::io::println(\"{}\", out);
                round = round + 1;
            }
            let words = [\"ab\", \"cde\"];
            std::io::println(\"{} {}\", words.len(), words[1].len());
        }";
    let line = "[1, 5, 6, 16]\n";
    assert_eq!(run(src), Ok(format!("{line}{line}{line}2 3\n")));
}

#[test]
fn a_missing_method_still_fails_after_other_types_are_cached() {
    let src = "
        struct A { n: i64 }
        struct B { n: i64 }
        impl A { fn get(self) -> i64 { self.n } }
        fn main() {
            let a = A { n: 1 };
            a.get();
            a.get();
            let b = B { n: 2 };
            b.get();
        }";
    let error = run(src).unwrap_err();
    assert!(error.contains("no method `get`"), "{error}");
}

#[test]
fn a_returning_function_drops_its_values() {
    use facet::Facet;
    use std::sync::atomic::{AtomicUsize, Ordering};

    static DROPPED: AtomicUsize = AtomicUsize::new(0);

    /// Counts a drop when the last clone of a token goes away.
    struct Flag;
    impl Drop for Flag {
        fn drop(&mut self) {
            DROPPED.fetch_add(1, Ordering::SeqCst);
        }
    }

    #[derive(Facet, Clone)]
    #[facet(opaque)]
    // The flag is held only for its drop.
    struct Token(#[allow(dead_code)] Arc<Flag>);

    impl std::fmt::Display for Token {
        fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            write!(f, "Token")
        }
    }

    let registry = Arc::new(xur_std::registry());
    {
        let mut m = registry.module("drops");
        m.ty_named::<Token>("Token");
        m.function("token", || -> Token { Token(Arc::new(Flag)) });
        m.function("dropped", || -> i64 {
            DROPPED.load(Ordering::SeqCst) as i64
        });
    }

    // The token is dropped when `hold` returns: the native `dropped()` call
    // right after sees it, with no other xur call in between to reuse the
    // returned frame.
    let src = r#"
        use std::assert;
        use drops;
        fn hold() -> i64 {
            let token = drops::token();
            drops::dropped()
        }
        fn main() {
            assert::is_eq(hold(), 0);
            assert::is_eq(drops::dropped(), 1);
        }
    "#;
    let loader = MemoryFileLoader::new([("main.xur", src)]);
    let (program, diags) = Program::load(
        Path::new("main.xur"),
        Box::new(loader),
        Box::new(Arc::clone(&registry)),
        Some(xur_std::PRELUDE),
    )
    .unwrap();
    assert!(diags.is_empty(), "{diags:#?}");
    let vm = Vm::new(program, registry, Box::new(Output::default()));
    vm.run_main().map_err(|e| e.into_message()).unwrap();
}

#[test]
fn a_closure_returning_its_captured_variable_keeps_it() {
    // `return count` returns the capture itself; it is still written back to
    // the closure, so the next call sees the updated value.
    let src = "
        fn main() {
            let count = 0;
            let bump = || { count = count + 1; count };
            let a = bump();
            let b = bump();
            let c = bump();
            std::io::println(\"{} {} {}\", a, b, c);
        }";
    assert_eq!(run(src), Ok("1 2 3\n".into()));
}

#[test]
fn a_type_argument_checks_the_fields_of_its_parameter() {
    let ok = run(
        "struct Game { gold: i64 }
         struct W<T> { v: T, n: i64 }
         fn f(o: Option<Game>) -> i64 { match o { Some(g) => g.gold, None => 0 } }
         fn w(x: W<u8>) -> u8 { x.v }
         fn main() {
             std::io::println(\"{} {} {}\", f(Some(Game { gold: 3 })), f(None), w(W { v: 7, n: 1 }));
         }",
    );
    assert_eq!(ok, Ok("3 0 7\n".to_string()));
    let err = run("struct Game { gold: i64 }
         fn f(o: Option<Game>) -> i64 { 0 }
         fn main() { f(Some(5)); }")
    .unwrap_err();
    assert!(err.contains("expected `Option<Game>`"), "{err}");
}

#[test]
fn an_integer_literal_takes_the_type_it_meets() {
    let src = r#"
        use std::assert;
        use std::any;
        fn bump(x: u8) -> u8 { x + 1 }
        fn bump_via_let(x: u8) -> u8 { let y = x + 1; y }
        fn main() {
            // Returned directly or through a `let`, x + 1 is u8 arithmetic.
            assert::is_eq(bump(255), 0);
            assert::is_eq(bump_via_let(255), 0);
            // Two literals stay untyped (reading as i64) until a type check.
            let a = 1 + 2;
            assert::is_eq(i64, any::type_of(a));
            let b: u16 = a * 1000;
            assert::is_eq(u16, any::type_of(b));
            assert::is_eq(i64, any::type_of(-5));
            // Untyped overflow wraps like i64.
            assert::is_eq(9223372036854775807 + 1, -9223372036854775807 - 1);
            // A literal finds the same map key as a typed integer.
            let m = #{1: "one"};
            let k: u8 = 1;
            assert::is_eq(m[k], "one");
        }
    "#;
    assert_eq!(run(src), Ok(String::new()));
}

#[test]
fn an_integer_literal_that_does_not_fit_its_operand_raises() {
    let src = "fn f(x: u8) -> u8 { x + 300 } fn main() { f(1); }";
    let err = run(src).unwrap_err();
    assert!(err.contains("expected `u8`, found 300"), "{err}");
}

// Frames run in windows of one register stack; these exercise its edges.

#[test]
fn deep_recursion_crosses_register_stack_chunks() {
    // Each frame holds a few dozen registers, so 400 levels span several
    // 4096-register chunks; every caller's registers must survive its callees.
    let out = run(r#"
        fn down(n: i64, tag: str) -> i64 {
            let a = n + 1; let b = a * 2; let c = b - a; let d = c + n;
            let s = tag + "!";
            if n == 0 { return s.len(); }
            let below = down(n - 1, tag);
            below + d - c
        }
        fn main() { std::io::println("{}", down(400, "x")); }
    "#)
    .unwrap();
    assert_eq!(out.trim(), "80202");
}

#[test]
fn a_closure_mutating_a_capture_in_a_loop() {
    let out = run(r#"
        fn main() {
            let total = 0;
            // The closure keeps its own copy of `total` between calls.
            let add = |x| { total = total + x; total };
            let i = 0;
            let last = 0;
            while i < 10 { last = add(i); i = i + 1; }
            std::io::println("{}", last);
        }
    "#)
    .unwrap();
    assert_eq!(out.trim(), "45");
}

#[test]
fn a_native_callback_recursing_into_the_vm() {
    // `map` calls back into the VM, which recurses and maps again.
    let out = run(r#"
        fn depth(n: i64) -> i64 {
            if n == 0 { return 0; }
            [n].map(|x| depth(x - 1) + 1)[0]
        }
        fn main() { std::io::println("{}", depth(50)); }
    "#)
    .unwrap();
    assert_eq!(out.trim(), "50");
}

#[test]
fn an_error_deep_in_calls_leaves_the_caller_running() {
    // An error raised many frames down unwinds through every window; calls
    // made afterwards still find their registers intact.
    let out = run(r#"
        fn fail(n: i64) -> Result<i64> {
            if n == 0 { return Err("bottom"); }
            let r = fail(n - 1)?;
            Ok(r + 1)
        }
        fn main() {
            let kept = "kept";
            let r = fail(30);
            let again = fail(5);
            std::io::println("{} {} {}", r.is_err(), again.is_err(), kept);
        }
    "#)
    .unwrap();
    assert_eq!(out.trim(), "true true kept");
}

// Folded bytecode (results written straight into variables) runs the same.
#[test]
fn folded_assignments_keep_their_meaning() {
    let out = run(r#"
        fn main() {
            let s = 0; let i = 0;
            while i < 5 { s = s + i; i = i + 1; }
            let a = 1; let b = 2;
            let t = a; a = b; b = t;
            let x = 3; x = x * x + x;
            std::io::println("{} {} {} {}", s, a, b, x);
        }
    "#)
    .unwrap();
    assert_eq!(out.trim(), "10 2 1 12");
}

#[test]
fn parameter_and_result_checks_still_retag_and_reject() {
    let out = run(r#"
        fn small(x: u8) -> u8 { x }
        fn same(x: i64) -> i64 { x + 1 }
        fn main() {
            let a = small(200);
            let b = same(41);
            std::io::println("{} {}", a, b);
        }
    "#)
    .unwrap();
    assert_eq!(out.trim(), "200 42");
    let err = run(r#"
        fn same(x: i64) -> i64 { x }
        fn main() { same(true); }
    "#)
    .unwrap_err();
    assert!(err.contains("expected `i64`"), "{err}");
    let err = run(r#"
        fn small(x: u8) -> u8 { x }
        fn main() { small(300); }
    "#)
    .unwrap_err();
    assert!(err.contains("expected `u8`"), "{err}");
}

#[test]
fn methods_take_their_arguments_from_the_callers_registers() {
    let out = run(r#"
        struct Acc { base: i64 }
        impl Acc {
            fn get(self) -> i64 { self.base }
            fn add(self, a: i64) -> i64 { self.base + a }
            fn sum3(self, a: i64, b: i64, c: i64) -> i64 { self.base + a + b + c }
            fn bumped(self) -> i64 { self.base = self.base + 100; self.base }
            fn same<T>(self, x: T) -> T { x }
        }
        fn main() {
            let acc = Acc { base: 1 };
            let total = 0;
            let i = 0;
            while i < 3 {
                total = total + acc.get() + acc.add(i) + acc.sum3(i, 2, 3);
                i = i + 1;
            }
            let bumped = acc.bumped();
            let xs = [1, 2, 3];
            let scaled = xs.map(|x| acc.add(x));
            xs.push(4);
            std::io::println("{} {} {} {} {} {}", total, bumped, acc.base, scaled, xs.len(), acc.same::<i64>(9));
        }
    "#)
    .unwrap();
    // get: 1+1+1; add: 1+2+3; sum3: (1+0+5)+(1+1+5)+(1+2+5)
    assert_eq!(out.trim(), "30 101 1 [2, 3, 4] 4 9");
}

#[test]
fn an_error_inside_a_native_method_callback_reaches_the_caller() {
    let err = run(r#"
        struct Div { by: i64 }
        impl Div { fn apply(self, x: i64) -> i64 { x / self.by } }
        fn main() {
            let d = Div { by: 0 };
            let xs = [1, 2];
            std::io::println("{}", xs.map(|x| d.apply(x)));
        }
    "#)
    .unwrap_err();
    assert!(err.contains("zero"), "{err}");
}

#[test]
fn field_sets_on_alternating_structs_still_coerce_and_reject() {
    let out = run(r#"
        struct A { x: i64, small: u8 }
        struct B { u: i64, name: str }
        fn main() {
            let a = A { x: 0, small: 1 };
            let b = B { u: 0, name: "b" };
            let i = 0;
            while i < 20 {
                a.x = a.x + 1;
                b.u = b.u + 2;
                a.small = 7;
                b.name = "n";
                i = i + 1;
            }
            let k: u8 = 7;
            std::io::println("{} {} {} {} {}", a.x, b.u, a.small, b.name, a.small == k);
        }
    "#)
    .unwrap();
    assert_eq!(out.trim(), "20 40 7 n true");
    let err = run(r#"
        struct A { x: i64 }
        struct B { u: i64 }
        fn main() {
            let a = A { x: 0 };
            let b = B { u: 0 };
            a.x = 1;
            b.u = 2;
            a.x = "no";
        }
    "#)
    .unwrap_err();
    assert!(err.contains("expected `i64`"), "{err}");
    let err = run(r#"
        struct A { small: u8 }
        struct B { u: i64 }
        fn main() {
            let a = A { small: 0 };
            let b = B { u: 0 };
            b.u = 2;
            a.small = 300;
        }
    "#)
    .unwrap_err();
    assert!(err.contains("expected `u8`"), "{err}");
}

#[test]
fn one_field_instruction_reads_and_writes_structs_of_different_layouts() {
    // `read` and `bump` each run one `Field`/`SetField` instruction on an `A`
    // (x at index 0) and a `B` (x at index 2) in turn, so each cached index
    // must be checked against the value's type before use.
    let out = run(r#"
        struct A { x: i64, y: i64 }
        struct B { y: i64, z: i64, x: i64 }
        fn read<T>(p: T) -> i64 { p.x }
        fn bump<T>(p: T) -> T { p.x = p.x + 1; p }
        fn main() {
            let a = A { x: 1, y: 2 };
            let b = B { y: 3, z: 4, x: 5 };
            let total = 0;
            let i = 0;
            while i < 4 {
                total = total + read(a) + read(b);
                a = bump(a);
                b = bump(b);
                i = i + 1;
            }
            std::io::println("{} {} {} {} {}", total, a.x, a.y, b.x, b.z);
        }
    "#)
    .unwrap();
    // read(a): 1+2+3+4; read(b): 5+6+7+8
    assert_eq!(out.trim(), "36 5 2 9 4");
}

#[test]
fn a_field_instruction_still_reads_records_and_reports_missing_fields() {
    let out = run(r#"
        struct A { x: i64 }
        fn first<T>(p: T) -> i64 { p.x }
        fn main() {
            let r: record = A { x: 7 };
            let parts = [first(A { x: 1 }), first(r), first(A { x: 2 })];
            let t = (8, 9);
            std::io::println("{} {}", parts, t.1);
        }
    "#)
    .unwrap();
    assert_eq!(out.trim(), "[1, 7, 2] 9");
    let err = run(r#"
        struct A { x: i64 }
        struct B { y: i64 }
        fn first<T>(p: T) -> i64 { p.x }
        fn main() { first(A { x: 1 }); first(B { y: 2 }); }
    "#)
    .unwrap_err();
    assert!(err.contains("no field `x`"), "{err}");
}

#[test]
fn typed_parameters_still_tell_structs_and_enum_variants_apart() {
    let out = run(r#"
        struct P { x: i64 }
        enum Shape { Dot, Line(i64) }
        fn px(p: P) -> i64 { p.x }
        fn len(s: Shape) -> i64 { match s { Shape::Dot => 0, Shape::Line(n) => n } }
        fn main() {
            std::io::println("{} {} {}", px(P { x: 3 }), len(Shape::Dot), len(Shape::Line(4)));
        }
    "#)
    .unwrap();
    assert_eq!(out.trim(), "3 0 4");
    let err = run(r#"
        struct P { x: i64 }
        struct Q { x: i64 }
        fn px(p: P) -> i64 { p.x }
        fn main() { px(Q { x: 1 }); }
    "#)
    .unwrap_err();
    assert!(err.contains("expected `P`"), "{err}");
}
