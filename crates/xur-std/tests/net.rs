//! `std::net` from scripts, over the loopback interface.

mod common;

#[test]
fn bytes_cross_a_tcp_connection_unchanged() {
    let printed = common::run_within(
        30,
        r#"use std::io; use std::net;
fn main() -> Result<(), io::Error> {
    let listener = net::TcpListener::bind("127.0.0.1:0")?;
    let client = net::TcpStream::connect(listener.local_addr()?)?;
    let (server, _) = listener.accept()?;
    client.write_bytes(b"\xff\x00\xfe")?;
    io::println("{}", server.read_bytes(16)?);
    // A character split across two reads arrives whole.
    client.write_bytes(b"caf\xc3")?;
    io::println("{}", server.read(16)?);
    client.write_bytes(b"\xa9!")?;
    io::println("{}", server.read(16)?);
    Ok(())
}"#,
    )
    .unwrap();
    assert_eq!(printed, "b\"\\xff\\x00\\xfe\"\ncaf\né!\n");
}

#[test]
fn a_read_with_a_timeout_gives_up() {
    let printed = common::run_within(
        30,
        r#"use std::io; use std::net;
fn main() -> Result<(), io::Error> {
    let listener = net::TcpListener::bind("127.0.0.1:0")?;
    let client = net::TcpStream::connect_timeout(listener.local_addr()?, 5.0)?;
    let (server, _) = listener.accept()?;
    server.set_read_timeout(0.05)?;
    server.set_write_timeout(1.0)?;
    io::println("{}", server.read_bytes(4).is_err());
    io::println("{}", server.read_line().is_err());
    // Cleared again: the read waits for the data.
    server.set_read_timeout(0.0)?;
    client.write("late\n")?;
    io::println("{}", server.read_line()?);

    let socket = net::UdpSocket::bind("127.0.0.1:0")?;
    socket.set_read_timeout(0.05)?;
    io::println("{}", socket.recv_from(16).is_err());
    socket.send_bytes_to(b"\xff\x01", socket.local_addr()?)?;
    let (data, _) = socket.recv_bytes_from(16)?;
    io::println("{}", data);
    Ok(())
}"#,
    )
    .unwrap();
    assert_eq!(printed, "true\ntrue\nlate\n\ntrue\nb\"\\xff\\x01\"\n");
}

#[test]
fn a_timeout_must_be_a_duration() {
    let error = common::error(
        r#"use std::net;
fn main() {
    let listener = net::TcpListener::bind("127.0.0.1:0").unwrap();
    let client = net::TcpStream::connect(listener.local_addr().unwrap()).unwrap();
    client.set_read_timeout(-1.0);
}"#,
    );
    assert!(error.contains("timeout"), "{error}");
}
