//! The standard library: files, threads, sockets, and the examples that use them.

use super::*;

#[test]
fn the_examples_run() {
    let output = run_files(&[
        (
            "example/lang/main.xur",
            include_str!("../../../../example/lang/main.xur"),
        ),
        (
            "example/lang/math.xur",
            include_str!("../../../../example/lang/math.xur"),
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
        include_str!("../../../../example/sync/channels.xur"),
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
    let src = include_str!("../../../../example/net/echo_server.xur");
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
