//! `std::http` in the browser: a transport over a synchronous
//! XMLHttpRequest, which a worker may make (scripts run in one, and block
//! while they wait, as with ureq natively). Cross-origin URLs need the
//! server to allow the read (CORS); headers the browser controls (Host,
//! User-Agent, …) are left to it.

use std::sync::Arc;

use js_sys::{ArrayBuffer, Uint8Array};
use wasm_bindgen::JsCast;
use web_sys::{XmlHttpRequest, XmlHttpRequestResponseType};
use xur::std::http::transport::{HttpRequest, HttpResponse, HttpTransport, set_transport};

struct Xhr;

fn text(e: wasm_bindgen::JsValue) -> String {
    e.dyn_ref::<js_sys::Error>()
        .map(|e| String::from(e.message()))
        .or_else(|| e.as_string())
        .unwrap_or_else(|| "the request failed".into())
}

/// A timeout as an XMLHttpRequest takes it: one longer than it can hold (49
/// days) is the longest it can.
const fn timeout_millis(secs: u64) -> u32 {
    let millis = secs.saturating_mul(1000);
    if millis > u32::MAX as u64 {
        u32::MAX
    } else {
        millis as u32
    }
}

// Checked as the crate is built: its tests don't run in a browser.
const _: () = {
    assert!(timeout_millis(30) == 30_000);
    assert!(timeout_millis(4_294_967) == 4_294_967_000);
    assert!(timeout_millis(4_294_968) == u32::MAX);
    assert!(timeout_millis(u64::MAX) == u32::MAX);
};

impl HttpTransport for Xhr {
    fn send(&self, request: &HttpRequest) -> Result<HttpResponse, String> {
        let xhr = XmlHttpRequest::new().map_err(text)?;
        xhr.open_with_async(&request.method, &request.url, false)
            .map_err(text)?;
        xhr.set_response_type(XmlHttpRequestResponseType::Arraybuffer);
        xhr.set_timeout(timeout_millis(request.timeout_secs));
        for (name, value) in &request.headers {
            // The browser refuses some (forbidden) headers: skip those.
            let _ = xhr.set_request_header(name, value);
        }
        match &request.body {
            Some(body) => xhr.send_with_opt_u8_array(Some(body)),
            None => xhr.send(),
        }
        .map_err(|e| format!("{} {}: {}", request.method, request.url, text(e)))?;
        let status = xhr.status().map_err(text)?;
        if status == 0 {
            return Err(format!(
                "{} {}: no response (offline, or the server doesn't allow cross-origin reads)",
                request.method, request.url
            ));
        }
        let headers = xhr
            .get_all_response_headers()
            .map_err(text)?
            .lines()
            .filter_map(|line| {
                let (k, v) = line.split_once(':')?;
                Some((k.trim().to_string(), v.trim().to_string()))
            })
            .collect();
        let body = xhr
            .response()
            .ok()
            .and_then(|r| r.dyn_into::<ArrayBuffer>().ok())
            .map(|b| Uint8Array::new(&b).to_vec())
            .unwrap_or_default();
        Ok(HttpResponse {
            status,
            status_text: xhr.status_text().unwrap_or_default(),
            url: xhr.response_url(),
            headers,
            body,
        })
    }
}

/// Makes `std::http` send through the browser (once per worker).
pub fn install() {
    set_transport(Arc::new(Xhr));
}
