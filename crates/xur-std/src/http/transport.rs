//! How `std::http` sends a request: a [`HttpTransport`], so hosts without
//! sockets bring their own. Native builds use ureq (the `http` feature); a
//! browser host (xur-wasm) sets one over the browser's HTTP. Other modules
//! (`std::re::dotnet::nuget`) send through [`send`] too.

use std::sync::{Arc, PoisonError, RwLock};

/// A request as a transport sends it: the URL has its query already.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HttpRequest {
    /// `GET`, `POST`, ….
    pub method: String,
    pub url: String,
    pub headers: Vec<(String, String)>,
    /// Shared with the request builder it came from, which may send it again.
    pub body: Option<Arc<Vec<u8>>>,
    pub timeout_secs: u64,
}

/// What came back, whatever the status (an error status is a response too).
#[derive(Clone, Debug, PartialEq, Eq, Default)]
pub struct HttpResponse {
    pub status: u16,
    pub status_text: String,
    /// Where it came from, after redirects.
    pub url: String,
    pub headers: Vec<(String, String)>,
    pub body: Vec<u8>,
}

impl HttpResponse {
    /// A header's value, by name in any case.
    pub fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case(name))
            .map(|(_, v)| v.as_str())
    }
}

/// Sends requests. `Err` is for a request that got no response (no
/// connection, a timeout, a refused cross-origin read).
pub trait HttpTransport: Send + Sync {
    fn send(&self, request: &HttpRequest) -> Result<HttpResponse, String>;
}

static TRANSPORT: RwLock<Option<Arc<dyn HttpTransport>>> = RwLock::new(None);

/// Held by tests that set the (process-wide) transport, so they don't race.
#[cfg(test)]
pub(crate) static TEST_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

/// Sets how requests are sent, for the whole process (a host without
/// sockets, or a test).
pub fn set_transport(transport: Arc<dyn HttpTransport>) {
    *TRANSPORT.write().unwrap_or_else(PoisonError::into_inner) = Some(transport);
}

/// Sends `request` with the transport set, else ureq where it's built in.
pub fn send(request: &HttpRequest) -> Result<HttpResponse, String> {
    let set = TRANSPORT
        .read()
        .unwrap_or_else(PoisonError::into_inner)
        .clone();
    match set {
        Some(transport) => transport.send(request),
        None => default_send(request),
    }
}

#[cfg(feature = "http")]
fn default_send(request: &HttpRequest) -> Result<HttpResponse, String> {
    ureq_transport::send(request)
}

#[cfg(not(feature = "http"))]
fn default_send(_request: &HttpRequest) -> Result<HttpResponse, String> {
    Err("no HTTP transport on this platform".into())
}

#[cfg(feature = "http")]
mod ureq_transport {
    use std::io::Read as _;

    use std::sync::OnceLock;

    use ureq::{RequestExt, ResponseExt};

    use super::{HttpRequest, HttpResponse};

    /// The agent every request goes through, so requests to one host reuse
    /// its connections.
    fn agent() -> &'static ureq::Agent {
        static AGENT: OnceLock<ureq::Agent> = OnceLock::new();
        AGENT.get_or_init(|| {
            ureq::Agent::config_builder()
                // An error status is a response; std::http decides what it means.
                .http_status_as_error(false)
                .build()
                .into()
        })
    }

    pub fn send(request: &HttpRequest) -> Result<HttpResponse, String> {
        let timeout = Some(std::time::Duration::from_secs(request.timeout_secs));
        let mut builder = ureq::http::Request::builder()
            .method(request.method.as_str())
            .uri(request.url.as_str());
        for (k, v) in &request.headers {
            builder = builder.header(k.as_str(), v.as_str());
        }
        // The timeout is this request's; the agent and its connections are shared.
        let resp = match &request.body {
            Some(body) => builder
                .body(body.as_slice())
                .map_err(crate::error_text)?
                .with_agent(agent())
                .configure()
                .timeout_global(timeout)
                .run(),
            None => builder
                .body(())
                .map_err(crate::error_text)?
                .with_agent(agent())
                .configure()
                .timeout_global(timeout)
                .run(),
        }
        .map_err(crate::error_text)?;
        let status = resp.status();
        let url = resp.get_uri().to_string();
        let headers = resp
            .headers()
            .iter()
            .map(|(k, v)| {
                (
                    k.to_string(),
                    String::from_utf8_lossy(v.as_bytes()).into_owned(),
                )
            })
            .collect();
        let mut body = Vec::new();
        resp.into_body()
            .as_reader()
            .read_to_end(&mut body)
            .map_err(|e| format!("failed to read response body: {e}"))?;
        Ok(HttpResponse {
            status: status.as_u16(),
            status_text: status.canonical_reason().unwrap_or("").to_string(),
            url,
            headers,
            body,
        })
    }

    #[cfg(test)]
    mod tests {
        use std::io::{BufRead, BufReader, Write};
        use std::net::TcpListener;
        use std::sync::atomic::{AtomicUsize, Ordering};
        use std::sync::{Arc, PoisonError};

        use super::super::{HttpRequest, TEST_LOCK};
        use super::send;

        /// Serves keep-alive responses on a local port, counting the
        /// connections it accepts.
        fn serve(header: &'static [u8]) -> (String, Arc<AtomicUsize>) {
            let listener = TcpListener::bind("127.0.0.1:0").unwrap();
            let url = format!("http://{}/", listener.local_addr().unwrap());
            let accepted = Arc::new(AtomicUsize::new(0));
            let count = Arc::clone(&accepted);
            std::thread::spawn(move || {
                for stream in listener.incoming() {
                    let Ok(stream) = stream else { return };
                    count.fetch_add(1, Ordering::SeqCst);
                    std::thread::spawn(move || {
                        let mut reader = BufReader::new(stream.try_clone().unwrap());
                        let mut stream = stream;
                        loop {
                            // A request has no body here: read to the blank line.
                            let mut line = String::new();
                            loop {
                                line.clear();
                                match reader.read_line(&mut line) {
                                    Ok(0) | Err(_) => return,
                                    Ok(_) if line == "\r\n" => break,
                                    Ok(_) => {}
                                }
                            }
                            let mut response = b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\n".to_vec();
                            response.extend_from_slice(header);
                            response.extend_from_slice(b"\r\n\r\nok");
                            if stream.write_all(&response).is_err() {
                                return;
                            }
                        }
                    });
                }
            });
            (url, accepted)
        }

        fn get(url: &str) -> HttpRequest {
            HttpRequest {
                method: "GET".into(),
                url: url.into(),
                headers: Vec::new(),
                body: None,
                timeout_secs: 10,
            }
        }

        #[test]
        fn a_header_that_is_not_ascii_keeps_its_text() {
            let _lock = TEST_LOCK.lock().unwrap_or_else(PoisonError::into_inner);
            let (url, _) = serve(b"X-Name: caf\xc3\xa9");
            let response = send(&get(&url)).unwrap();
            assert_eq!(response.header("x-name"), Some("caf\u{e9}"));
            let (url, _) = serve(b"X-Name: caf\xe9");
            let response = send(&get(&url)).unwrap();
            assert_eq!(response.header("x-name"), Some("caf\u{fffd}"));
        }

        #[test]
        fn requests_to_one_host_share_a_connection() {
            let _lock = TEST_LOCK.lock().unwrap_or_else(PoisonError::into_inner);
            let (url, accepted) = serve(b"X-A: b");
            for _ in 0..3 {
                assert_eq!(send(&get(&url)).unwrap().body, b"ok");
            }
            assert_eq!(accepted.load(Ordering::SeqCst), 1);
        }
    }
}
