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
use std::net::{self, ToSocketAddrs};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use facet::Facet;
#[cfg(unix)]
use xur_runtime::registry::ModuleBuilder;
use xur_runtime::registry::TypeBuilder;
use xur_runtime::{Raise, Registry, RunResult, RuntimeError, XurBytes, XurStr, lock};

use crate::io::Error as IoError;

/// The most one read asks the OS for. A read returns what has arrived, so a
/// larger `max` only sizes the buffer; this keeps a script's number from
/// becoming an allocation of that size.
const READ_CHUNK: usize = 1 << 20;

/// The largest UDP datagram.
const DATAGRAM: usize = 1 << 16;

/// A buffer for a read of up to `max` bytes, at most `limit` long.
fn read_buffer(max: u32, limit: usize) -> Vec<u8> {
    vec![0; usize::try_from(max).map_or(limit, |max| max.min(limit))]
}

/// A timeout given in seconds: `None` (no timeout) for zero.
fn timeout(seconds: f64) -> RunResult<Option<Duration>> {
    if seconds == 0.0 {
        return Ok(None);
    }
    Duration::try_from_secs_f64(seconds)
        .map(Some)
        .map_err(|_| RuntimeError::new(format!("{seconds} is not a timeout in seconds")))
}

/// Decodes `bytes` (the undecoded tail of the last read, then what was just
/// read) as UTF-8. A character cut off at the end is kept in `pending` for
/// the next read instead of being shown as a replacement character; bytes
/// that are not UTF-8 at all are replaced.
fn decode_stream_text(pending: &mut Vec<u8>, read: &[u8]) -> String {
    pending.extend_from_slice(read);
    let mut text = String::new();
    let mut rest = pending.as_slice();
    let mut cut_off = Vec::new();
    while !rest.is_empty() {
        match std::str::from_utf8(rest) {
            Ok(valid) => {
                text.push_str(valid);
                break;
            }
            Err(error) => {
                let (valid, after) = rest.split_at(error.valid_up_to());
                text.push_str(&String::from_utf8_lossy(valid));
                match error.error_len() {
                    Some(invalid) => {
                        text.push(char::REPLACEMENT_CHARACTER);
                        rest = &after[invalid..];
                    }
                    // The end of the data falls inside a character. With
                    // nothing new read the stream has ended, so it never
                    // will be completed.
                    None if read.is_empty() => {
                        text.push(char::REPLACEMENT_CHARACTER);
                        break;
                    }
                    None => {
                        cut_off = after.to_vec();
                        break;
                    }
                }
            }
        }
    }
    *pending = cut_off;
    text
}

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
            /// The bytes of a character that `read` saw the start of.
            pending: Arc<Mutex<Vec<u8>>>,
        }

        impl $name {
            fn new(socket: $socket) -> std::io::Result<Self> {
                let reader = socket.try_clone()?;
                Ok(Self {
                    reader: Arc::new(Mutex::new(BufReader::new(reader))),
                    writer: Arc::new(Mutex::new(socket)),
                    pending: Arc::new(Mutex::new(Vec::new())),
                })
            }

            /// Registers the methods every stream has.
            fn methods(ty: &mut TypeBuilder<'_, $name>) {
                ty.named_method("write", &["text"], |stream: &$name, text: XurStr| {
                    lock(&stream.writer)
                        .write_all(text.as_bytes())
                        .map_err(IoError::from)
                })
                .named_method(
                    "write_bytes",
                    &["data"],
                    |stream: &$name, data: XurBytes| {
                        // Copied out first: the buffer is not kept locked
                        // while the socket blocks.
                        let data = lock(&data.0).clone();
                        lock(&stream.writer).write_all(&data).map_err(IoError::from)
                    },
                )
                .method("read_line", |stream: &$name| {
                    let mut line = String::new();
                    lock(&stream.reader)
                        .read_line(&mut line)
                        .map(|_| line)
                        .map_err(IoError::from)
                })
                .named_method("read", &["max"], |stream: &$name, max: u32| {
                    let mut buffer = read_buffer(max, READ_CHUNK);
                    let read = lock(&stream.reader)
                        .read(&mut buffer)
                        .map_err(IoError::from)?;
                    Ok::<_, IoError>(decode_stream_text(
                        &mut lock(&stream.pending),
                        &buffer[..read],
                    ))
                })
                .named_method("read_bytes", &["max"], |stream: &$name, max: u32| {
                    let mut buffer = read_buffer(max, READ_CHUNK);
                    let read = lock(&stream.reader)
                        .read(&mut buffer)
                        .map_err(IoError::from)?;
                    buffer.truncate(read);
                    Ok::<_, IoError>(buffer)
                })
                // How long a read or a write waits before it fails; zero
                // waits for as long as it takes.
                .named_method(
                    "set_read_timeout",
                    &["seconds"],
                    |stream: &$name, seconds: f64| -> Raise<Result<(), IoError>> {
                        Raise(timeout(seconds).map(|timeout| {
                            lock(&stream.reader)
                                .get_ref()
                                .set_read_timeout(timeout)
                                .map_err(IoError::from)
                        }))
                    },
                )
                .named_method(
                    "set_write_timeout",
                    &["seconds"],
                    |stream: &$name, seconds: f64| -> Raise<Result<(), IoError>> {
                        Raise(timeout(seconds).map(|timeout| {
                            lock(&stream.writer)
                                .set_write_timeout(timeout)
                                .map_err(IoError::from)
                        }))
                    },
                )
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
            .ty::<TcpListener>()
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
        let mut stream = module.ty::<TcpStream>();
        TcpStream::methods(&mut stream);
        stream
            .named_function("connect", &["address"], |address: XurStr| {
                let socket = net::TcpStream::connect(&*address).map_err(IoError::from)?;
                TcpStream::new(socket).map_err(IoError::from)
            })
            // `connect` that gives up after `seconds`, trying each address
            // the name resolves to in turn.
            .named_function(
                "connect_timeout",
                &["address", "seconds"],
                |address: XurStr, seconds: f64| -> Raise<Result<TcpStream, IoError>> {
                    Raise(timeout(seconds).map(|timeout| {
                        let Some(timeout) = timeout else {
                            let socket = net::TcpStream::connect(&*address)?;
                            return Ok(TcpStream::new(socket)?);
                        };
                        let mut last_error = std::io::Error::new(
                            std::io::ErrorKind::InvalidInput,
                            "the address resolves to nothing",
                        );
                        for candidate in address.to_socket_addrs()? {
                            match net::TcpStream::connect_timeout(&candidate, timeout) {
                                Ok(socket) => return Ok(TcpStream::new(socket)?),
                                Err(error) => last_error = error,
                            }
                        }
                        Err(IoError::from(last_error))
                    }))
                },
            );

        module
            .ty::<UdpSocket>()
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
            .named_method(
                "send_bytes_to",
                &["data", "address"],
                |socket: &UdpSocket, data: XurBytes, address: XurStr| {
                    let data = lock(&data.0).clone();
                    socket.0.send_to(&data, &*address).map_err(IoError::from)
                },
            )
            .named_method("recv_from", &["max"], |socket: &UdpSocket, max: u32| {
                let mut buffer = read_buffer(max, DATAGRAM);
                let (read, from) = socket.0.recv_from(&mut buffer).map_err(IoError::from)?;
                let text = String::from_utf8_lossy(&buffer[..read]).into_owned();
                Ok::<_, IoError>((text, from.to_string()))
            })
            .named_method(
                "recv_bytes_from",
                &["max"],
                |socket: &UdpSocket, max: u32| {
                    let mut buffer = read_buffer(max, DATAGRAM);
                    let (read, from) = socket.0.recv_from(&mut buffer).map_err(IoError::from)?;
                    buffer.truncate(read);
                    Ok::<_, IoError>((buffer, from.to_string()))
                },
            )
            .named_method(
                "set_read_timeout",
                &["seconds"],
                |socket: &UdpSocket, seconds: f64| -> Raise<Result<(), IoError>> {
                    Raise(
                        timeout(seconds).map(|timeout| {
                            socket.0.set_read_timeout(timeout).map_err(IoError::from)
                        }),
                    )
                },
            )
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
        .ty::<UnixListener>()
        .named_function("bind", &["path"], |path: XurStr| {
            unix::UnixListener::bind(&*path)
                .map(|listener| UnixListener(Arc::new(listener)))
                .map_err(IoError::from)
        })
        .method("accept", |listener: &UnixListener| {
            let (socket, _) = listener.0.accept().map_err(IoError::from)?;
            UnixStream::new(socket).map_err(IoError::from)
        });
    let mut stream = module.ty::<UnixStream>();
    UnixStream::methods(&mut stream);
    stream.named_function("connect", &["path"], |path: XurStr| {
        let socket = unix::UnixStream::connect(&*path).map_err(IoError::from)?;
        UnixStream::new(socket).map_err(IoError::from)
    });
}
