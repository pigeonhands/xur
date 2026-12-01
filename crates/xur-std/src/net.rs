//! `std::net`: TCP, UDP and Unix-domain sockets, with a simple text
//! interface. Errors arrive as the shared `io::Error` (see `std::io`).
//!
//! ```text
//! let listener = std::net::TcpListener::bind("127.0.0.1:8080").unwrap();
//! let (client, address) = listener.accept().unwrap();
//! client.write("hello\n").unwrap();
//! let line = client.read_line().unwrap();
//! ```

use std::io::{BufRead, BufReader, Read, Write};
use std::net;
use std::sync::{Arc, Mutex};

use facet::Facet;
#[cfg(unix)]
use xur_runtime::registry::ModuleBuilder;
use xur_runtime::registry::TypeBuilder;
use xur_runtime::{Registry, XurStr, lock};

use crate::io::Error as IoError;

/// Defines a stream type: a socket that is read through a buffer, so
/// whole lines can be read, and written directly.
macro_rules! stream {
    ($name:ident, $socket:ty, $doc:literal) => {
        #[doc = $doc]
        #[derive(Facet, Clone)]
        #[facet(opaque)]
        pub struct $name {
            reader: Arc<Mutex<BufReader<$socket>>>,
            writer: Arc<Mutex<$socket>>,
        }

        impl $name {
            fn new(socket: $socket) -> std::io::Result<Self> {
                let reader = socket.try_clone()?;
                Ok(Self {
                    reader: Arc::new(Mutex::new(BufReader::new(reader))),
                    writer: Arc::new(Mutex::new(socket)),
                })
            }

            /// Registers the methods every stream has.
            fn methods(ty: &mut TypeBuilder<'_, $name>) {
                ty.named_method("write", &["text"], |stream: &$name, text: XurStr| {
                    lock(&stream.writer)
                        .write_all(text.as_bytes())
                        .map_err(IoError::from)
                })
                .method("read_line", |stream: &$name| {
                    let mut line = String::new();
                    lock(&stream.reader)
                        .read_line(&mut line)
                        .map(|_| line)
                        .map_err(IoError::from)
                })
                .named_method("read", &["max"], |stream: &$name, max: u32| {
                    let mut buffer = vec![0; max as usize];
                    let read = lock(&stream.reader)
                        .read(&mut buffer)
                        .map_err(IoError::from)?;
                    Ok::<_, IoError>(String::from_utf8_lossy(&buffer[..read]).into_owned())
                })
                .method("shutdown", |stream: &$name| {
                    lock(&stream.writer)
                        .shutdown(net::Shutdown::Both)
                        .map_err(IoError::from)
                });
            }
        }
    };
}

stream!(TcpStream, net::TcpStream, "A TCP connection.");

#[cfg(unix)]
stream!(
    UnixStream,
    std::os::unix::net::UnixStream,
    "A connection over a Unix-domain socket."
);

/// A TCP socket accepting connections.
#[derive(Facet, Clone)]
#[facet(opaque)]
pub struct TcpListener(Arc<net::TcpListener>);

/// A UDP socket.
#[derive(Facet, Clone)]
#[facet(opaque)]
pub struct UdpSocket(Arc<net::UdpSocket>);

/// A Unix-domain socket accepting connections.
#[cfg(unix)]
#[derive(Facet, Clone)]
#[facet(opaque)]
pub struct UnixListener(Arc<std::os::unix::net::UnixListener>);

pub(crate) fn register(registry: &Registry) {
    registry.lazy_module("std::net", |module| {
        module
            .ty::<TcpListener>("TcpListener")
            .named_function("bind", &["address"], |address: XurStr| {
                net::TcpListener::bind(&*address)
                    .map(|listener| TcpListener(Arc::new(listener)))
                    .map_err(IoError::from)
            })
            .method("accept", |listener: &TcpListener| {
                let (socket, address) = listener.0.accept().map_err(IoError::from)?;
                let stream = TcpStream::new(socket).map_err(IoError::from)?;
                Ok::<_, IoError>((stream, address.to_string()))
            })
            .method("local_addr", |listener: &TcpListener| {
                listener
                    .0
                    .local_addr()
                    .map(|a| a.to_string())
                    .map_err(IoError::from)
            });
        let mut stream = module.ty::<TcpStream>("TcpStream");
        TcpStream::methods(&mut stream);
        stream.named_function("connect", &["address"], |address: XurStr| {
            let socket = net::TcpStream::connect(&*address).map_err(IoError::from)?;
            TcpStream::new(socket).map_err(IoError::from)
        });

        module
            .ty::<UdpSocket>("UdpSocket")
            .named_function("bind", &["address"], |address: XurStr| {
                net::UdpSocket::bind(&*address)
                    .map(|socket| UdpSocket(Arc::new(socket)))
                    .map_err(IoError::from)
            })
            .named_method(
                "send_to",
                &["text", "address"],
                |socket: &UdpSocket, text: XurStr, address: XurStr| {
                    socket
                        .0
                        .send_to(text.as_bytes(), &*address)
                        .map_err(IoError::from)
                },
            )
            .named_method("recv_from", &["max"], |socket: &UdpSocket, max: u32| {
                let mut buffer = vec![0; max as usize];
                let (read, from) = socket.0.recv_from(&mut buffer).map_err(IoError::from)?;
                let text = String::from_utf8_lossy(&buffer[..read]).into_owned();
                Ok::<_, IoError>((text, from.to_string()))
            })
            .method("local_addr", |socket: &UdpSocket| {
                socket
                    .0
                    .local_addr()
                    .map(|a| a.to_string())
                    .map_err(IoError::from)
            });

        #[cfg(unix)]
        register_unix(module);
    });
}

#[cfg(unix)]
fn register_unix(module: &mut ModuleBuilder<'_>) {
    use std::os::unix::net as unix;

    module
        .ty::<UnixListener>("UnixListener")
        .named_function("bind", &["path"], |path: XurStr| {
            unix::UnixListener::bind(&*path)
                .map(|listener| UnixListener(Arc::new(listener)))
                .map_err(IoError::from)
        })
        .method("accept", |listener: &UnixListener| {
            let (socket, _) = listener.0.accept().map_err(IoError::from)?;
            UnixStream::new(socket).map_err(IoError::from)
        });
    let mut stream = module.ty::<UnixStream>("UnixStream");
    UnixStream::methods(&mut stream);
    stream.named_function("connect", &["path"], |path: XurStr| {
        let socket = unix::UnixStream::connect(&*path).map_err(IoError::from)?;
        UnixStream::new(socket).map_err(IoError::from)
    });
}
