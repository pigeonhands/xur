//! `std::http` from scripts, over a transport that answers without a network.

mod common;

use std::sync::Arc;

use xur_std::http::transport::{HttpRequest, HttpResponse, HttpTransport, set_transport};

/// Answers every request with the status named by the URL's last path
/// segment and a JSON body.
struct ByPath;

impl HttpTransport for ByPath {
    fn send(&self, request: &HttpRequest) -> Result<HttpResponse, String> {
        let status = request
            .url
            .rsplit('/')
            .next()
            .and_then(|segment| segment.parse().ok())
            .ok_or("no route to host")?;
        Ok(HttpResponse {
            status,
            status_text: "Status".into(),
            url: request.url.clone(),
            headers: vec![("Retry-After".into(), "3".into())],
            body: br#"{"detail":"told you"}"#.to_vec(),
        })
    }
}

// One test: the transport is process-wide.
#[test]
fn an_error_status_is_a_response_with_its_body_and_headers() {
    set_transport(Arc::new(ByPath));
    let printed = common::output(
        r#"use std::http;
use std::io;
fn main() {
    let ok = http::get("https://example.test/200").unwrap();
    io::println("{} {}", ok.status(), ok.is_success());
    let missing = http::get("https://example.test/404").unwrap();
    io::println("{} {} {}", missing.status(), missing.is_success(), missing.text());
    let busy = http::request("POST", "https://example.test/503").send().unwrap();
    io::println("{} {} {}", busy.status(), busy.header("retry-after"), busy.json().unwrap().detail);
    io::println("{}", http::get("https://example.test/nowhere").is_err());
}"#,
    );
    assert_eq!(
        printed,
        "200 true\n404 false {\"detail\":\"told you\"}\n503 Some(\"3\") told you\ntrue\n"
    );
}
