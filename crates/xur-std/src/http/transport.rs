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
    pub body: Option<Vec<u8>>,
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

    use ureq::ResponseExt;

    use super::{HttpRequest, HttpResponse};

    pub fn send(request: &HttpRequest) -> Result<HttpResponse, String> {
        let config = ureq::Agent::config_builder()
            .timeout_global(Some(std::time::Duration::from_secs(request.timeout_secs)))
            // An error status is a response; std::http decides what it means.
            .http_status_as_error(false)
            .build();
        let agent = ureq::Agent::new_with_config(config);
        let mut builder = ureq::http::Request::builder()
            .method(request.method.as_str())
            .uri(request.url.as_str());
        for (k, v) in &request.headers {
            builder = builder.header(k.as_str(), v.as_str());
        }
        let resp = match &request.body {
            Some(body) => agent.run(builder.body(body.clone()).map_err(crate::error_text)?),
            None => agent.run(builder.body(()).map_err(crate::error_text)?),
        }
        .map_err(crate::error_text)?;
        let status = resp.status();
        let url = resp.get_uri().to_string();
        let headers = resp
            .headers()
            .iter()
            .map(|(k, v)| (k.to_string(), v.to_str().unwrap_or("").to_string()))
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
}
