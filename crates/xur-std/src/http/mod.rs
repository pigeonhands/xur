//! `std::http`: HTTP requests, sent through a [`transport`] (ureq natively,
//! the host's elsewhere).

pub mod transport;

use std::sync::Arc;

use crate::describe::Record;
use facet::Facet;
use xur_runtime::convert::into_value;
use xur_runtime::registry::RawSig;
use xur_runtime::{
    Context, Dyn, NativeObject, OneOf, Registry, RunResult, RuntimeError, TypeDesc, Value,
    XurBytes, XurStr, lock, one_of,
};

use crate::result;

one_of! {
    /// A request body: a string or raw bytes.
    enum Body {
        Text(XurStr),
        Bytes(XurBytes),
    }
}

/// Builder-method helper: clone the builder, apply `change`, return the new one.
fn configured_rb(rb: &RequestBuilder, change: impl FnOnce(&mut RequestBuilder)) -> RequestBuilder {
    let mut rb = rb.clone();
    change(&mut rb);
    rb
}

pub(crate) fn register(registry: &Registry) {
    registry.lazy_module("std::http", |module| {
        module
            .raw_function_sig("get", url_only(), http_get)
            .raw_function_sig("post", url_and_body(), http_post)
            .raw_function_sig("put", url_and_body(), http_put)
            .raw_function_sig("patch", url_and_body(), http_patch)
            .raw_function_sig("delete", url_only(), http_delete)
            .raw_function_sig("head", url_only(), http_head)
            .raw_function_sig(
                "request",
                RawSig::new()
                    .param("method", TypeDesc::STR)
                    .param("url", TypeDesc::STR)
                    .returns(TypeDesc::of::<RequestBuilder>()),
                http_request,
            );

        module
            .ty::<RequestBuilder>()
            .named_method(
                "header",
                &["name", "value"],
                |rb: &RequestBuilder, name: XurStr, value: XurStr| {
                    configured_rb(rb, |rb| {
                        rb.headers.push((name.to_string(), value.to_string()))
                    })
                },
            )
            .named_method(
                "bearer_auth",
                &["token"],
                |rb: &RequestBuilder, token: XurStr| {
                    configured_rb(rb, |rb| {
                        rb.headers
                            .push(("authorization".into(), format!("Bearer {}", &*token)))
                    })
                },
            )
            .named_method(
                "basic_auth",
                &["user", "pass"],
                |rb: &RequestBuilder, user: XurStr, pass: XurStr| {
                    configured_rb(rb, |rb| {
                        let encoded = base64_encode(format!("{}:{}", &*user, &*pass).as_bytes());
                        rb.headers
                            .push(("authorization".into(), format!("Basic {encoded}")));
                    })
                },
            )
            .named_method(
                "body",
                &["body"],
                |rb: &RequestBuilder, body: OneOf<Body>| {
                    let bytes = match body.0 {
                        Body::Text(s) => s.as_bytes().to_vec(),
                        Body::Bytes(b) => lock(&b.0).clone(),
                    };
                    configured_rb(rb, |rb| rb.body = Some(Arc::new(bytes)))
                },
            )
            .raw_method_sig(
                "json_body",
                RawSig::new()
                    .param("value", TypeDesc::ANY)
                    .returns(TypeDesc::of::<RequestBuilder>()),
                rb_json_body,
            )
            .named_method("timeout", &["secs"], |rb: &RequestBuilder, secs: u64| {
                configured_rb(rb, |rb| rb.timeout_secs = Some(secs))
            })
            .named_method(
                "query",
                &["key", "value"],
                |rb: &RequestBuilder, key: XurStr, value: XurStr| {
                    configured_rb(rb, |rb| {
                        rb.query_params.push((key.to_string(), value.to_string()))
                    })
                },
            )
            .raw_method_sig("send", RawSig::new().returns(response()), rb_send);

        module
            .ty::<Response>()
            .method("status", |r: &Response| r.status as i64)
            // Whether the status is a success (200 to 299).
            .method("is_success", |r: &Response| (200..300).contains(&r.status))
            .method("status_text", |r: &Response| r.status_text.clone())
            .method("url", |r: &Response| r.url.clone())
            .method("text", |r: &Response| {
                String::from_utf8_lossy(&r.body).into_owned()
            })
            .raw_method_sig(
                "bytes",
                RawSig::new().returns(TypeDesc::of::<Vec<u8>>()),
                resp_bytes,
            )
            .raw_method_sig(
                "json",
                RawSig::new().returns(TypeDesc::result(TypeDesc::ANY, TypeDesc::STR)),
                resp_json,
            )
            .named_method(
                "header",
                &["name"],
                |r: &Response, name: XurStr| -> Option<String> {
                    let lower = name.to_lowercase();
                    r.headers
                        .iter()
                        .find(|(k, _)| k.to_lowercase() == lower)
                        .map(|(_, v)| v.clone())
                },
            )
            .method("headers", |r: &Response| -> Dyn<Record> {
                let fields: Vec<(xur_span::Symbol, Value)> = r
                    .headers
                    .iter()
                    .map(|(k, v)| (xur_span::Symbol::intern(k), Value::str(v)))
                    .collect();
                Dyn::new(Value::Record(xur_runtime::Record::new(fields).into()))
            });
    });
}

/// What a request gives: `Result<Response, str>`.
fn response() -> TypeDesc {
    TypeDesc::of::<Result<Response, String>>()
}

/// `get(url)`, `delete(url)`, `head(url)`.
fn url_only() -> RawSig {
    RawSig::new()
        .param("url", TypeDesc::STR)
        .returns(response())
}

/// `post(url, body?)`, `put` and `patch`: the body a string or bytes.
fn url_and_body() -> RawSig {
    RawSig::new()
        .param("url", TypeDesc::STR)
        .optional("body", TypeDesc::union([TypeDesc::STR, TypeDesc::BYTES]))
        .returns(response())
}

// ── Response ───────────────────────────────────────────────────────

#[derive(Clone, Facet)]
#[facet(opaque)]
struct Response {
    status: u16,
    status_text: String,
    headers: Vec<(String, String)>,
    body: Arc<Vec<u8>>,
    url: String,
}

impl std::fmt::Display for Response {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Response {{ {} {} }}", self.status, self.status_text)
    }
}

fn read_response(resp: transport::HttpResponse) -> Response {
    Response {
        status: resp.status,
        status_text: resp.status_text,
        headers: resp.headers,
        body: Arc::new(resp.body),
        url: resp.url,
    }
}

fn with_response<R>(value: &Value, f: impl FnOnce(&Response) -> R) -> RunResult<R> {
    match value {
        Value::Native(obj) => obj
            .with(f)
            .ok_or_else(|| RuntimeError::new("expected an HTTP Response")),
        _ => Err(RuntimeError::new("expected an HTTP Response")),
    }
}

fn resp_bytes(_cx: &mut dyn Context, args: &[Value]) -> RunResult<Value> {
    let [this] = args else {
        return Err(RuntimeError::new("`bytes` takes no arguments"));
    };
    let bytes = with_response(this, |r| r.body.as_ref().clone())?;
    Ok(Value::bytes(bytes))
}

fn resp_json(cx: &mut dyn Context, args: &[Value]) -> RunResult<Value> {
    let [this] = args else {
        return Err(RuntimeError::new("`json` takes no arguments"));
    };
    let text = with_response(this, |r| String::from_utf8_lossy(&r.body).into_owned())?;
    match crate::json::parse_str(cx, &text) {
        Ok(value) => Ok(result(cx, Ok(value))),
        Err(e) => Ok(result(cx, Err(e.into_message()))),
    }
}

// ── RequestBuilder ─────────────────────────────────────────────────

#[derive(Clone, Facet)]
#[facet(opaque)]
struct RequestBuilder {
    method: String,
    url: String,
    headers: Vec<(String, String)>,
    /// Shared by the builders made from this one, and what they send.
    body: Option<Arc<Vec<u8>>>,
    content_type: Option<String>,
    timeout_secs: Option<u64>,
    query_params: Vec<(String, String)>,
}

impl std::fmt::Display for RequestBuilder {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "RequestBuilder {{ {} {} }}", self.method, self.url)
    }
}

fn with_rb(value: &Value, f: impl FnOnce(&RequestBuilder) -> RequestBuilder) -> RunResult<Value> {
    match value {
        Value::Native(obj) => {
            let new = obj
                .with(f)
                .ok_or_else(|| RuntimeError::new("expected a RequestBuilder"))?;
            let new_obj = NativeObject::new(obj.ty, new);
            Ok(Value::Native(new_obj.into()))
        }
        _ => Err(RuntimeError::new("expected a RequestBuilder")),
    }
}

fn rb_json_body(cx: &mut dyn Context, args: &[Value]) -> RunResult<Value> {
    let [this, value] = args else {
        return Err(RuntimeError::new("`json_body` takes a value to serialize"));
    };
    let json_str = crate::json::stringify_value(cx, value)?;
    with_rb(this, |rb| {
        let mut rb = rb.clone();
        rb.body = Some(Arc::new(json_str.into_bytes()));
        rb.content_type = Some("application/json".into());
        rb
    })
}

fn rb_send(cx: &mut dyn Context, args: &[Value]) -> RunResult<Value> {
    let [this] = args else {
        return Err(RuntimeError::new("`send` takes no arguments"));
    };
    let rb = match this {
        Value::Native(obj) => obj
            .with(|rb: &RequestBuilder| rb.clone())
            .ok_or_else(|| RuntimeError::new("expected a RequestBuilder"))?,
        _ => return Err(RuntimeError::new("expected a RequestBuilder")),
    };
    match execute_request(&rb) {
        Ok(resp) => {
            let value = into_value(cx, resp)?;
            Ok(result(cx, Ok(value)))
        }
        Err(e) => Ok(result(cx, Err(e.into_message()))),
    }
}

fn execute_request(rb: &RequestBuilder) -> RunResult<Response> {
    let mut url = rb.url.clone();
    for (i, (k, v)) in rb.query_params.iter().enumerate() {
        let sep = if i == 0 && !url.contains('?') {
            '?'
        } else {
            '&'
        };
        url.push(sep);
        url.push_str(&percent_encode(k));
        url.push('=');
        url.push_str(&percent_encode(v));
    }
    let mut headers = rb.headers.clone();
    if let Some(ct) = &rb.content_type {
        headers.push(("content-type".into(), ct.clone()));
    }
    let uses_body = rb.body.is_some() || matches!(rb.method.as_str(), "POST" | "PUT" | "PATCH");
    let request = transport::HttpRequest {
        method: rb.method.clone(),
        url,
        headers,
        body: uses_body.then(|| rb.body.clone().unwrap_or_default()),
        timeout_secs: rb.timeout_secs.unwrap_or(30),
    };
    // Any status is a response: a 404 or a 500 comes back with its body and
    // headers, for the script to read. Only a request that got no response
    // (a network failure, a timeout) is an error.
    let resp = transport::send(&request).map_err(RuntimeError::new)?;
    Ok(read_response(resp))
}

/// `s` as a URL query component.
fn percent_encode(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for b in s.bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'~') {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

// ── Shorthand functions ────────────────────────────────────────────

fn http_get(cx: &mut dyn Context, args: &[Value]) -> RunResult<Value> {
    let [Value::Str(url)] = args else {
        return Err(RuntimeError::new("`get` takes a URL string"));
    };
    simple_request(cx, "GET", url, None)
}

fn http_post(cx: &mut dyn Context, args: &[Value]) -> RunResult<Value> {
    let (url, body) = match args {
        [Value::Str(url)] => (url, None),
        [Value::Str(url), Value::Str(body)] => (url, Some(body.as_bytes().to_vec())),
        [Value::Str(url), Value::Bytes(body)] => (url, Some(lock(body).clone())),
        _ => return Err(RuntimeError::new("`post` takes (url) or (url, body)")),
    };
    simple_request(cx, "POST", url, body)
}

fn http_put(cx: &mut dyn Context, args: &[Value]) -> RunResult<Value> {
    let (url, body) = match args {
        [Value::Str(url)] => (url, None),
        [Value::Str(url), Value::Str(body)] => (url, Some(body.as_bytes().to_vec())),
        [Value::Str(url), Value::Bytes(body)] => (url, Some(lock(body).clone())),
        _ => return Err(RuntimeError::new("`put` takes (url) or (url, body)")),
    };
    simple_request(cx, "PUT", url, body)
}

fn http_patch(cx: &mut dyn Context, args: &[Value]) -> RunResult<Value> {
    let (url, body) = match args {
        [Value::Str(url)] => (url, None),
        [Value::Str(url), Value::Str(body)] => (url, Some(body.as_bytes().to_vec())),
        [Value::Str(url), Value::Bytes(body)] => (url, Some(lock(body).clone())),
        _ => return Err(RuntimeError::new("`patch` takes (url) or (url, body)")),
    };
    simple_request(cx, "PATCH", url, body)
}

fn http_delete(cx: &mut dyn Context, args: &[Value]) -> RunResult<Value> {
    let [Value::Str(url)] = args else {
        return Err(RuntimeError::new("`delete` takes a URL string"));
    };
    simple_request(cx, "DELETE", url, None)
}

fn http_head(cx: &mut dyn Context, args: &[Value]) -> RunResult<Value> {
    let [Value::Str(url)] = args else {
        return Err(RuntimeError::new("`head` takes a URL string"));
    };
    simple_request(cx, "HEAD", url, None)
}

fn http_request(cx: &mut dyn Context, args: &[Value]) -> RunResult<Value> {
    let [Value::Str(method), Value::Str(url)] = args else {
        return Err(RuntimeError::new("`request` takes (method, url) strings"));
    };
    let rb = RequestBuilder {
        method: method.to_uppercase(),
        url: url.to_string(),
        headers: Vec::new(),
        body: None,
        content_type: None,
        timeout_secs: None,
        query_params: Vec::new(),
    };
    into_value(cx, rb)
}

fn simple_request(
    cx: &mut dyn Context,
    method: &str,
    url: &str,
    body: Option<Vec<u8>>,
) -> RunResult<Value> {
    let rb = RequestBuilder {
        method: method.into(),
        url: url.into(),
        headers: Vec::new(),
        body: body.map(Arc::new),
        content_type: None,
        timeout_secs: None,
        query_params: Vec::new(),
    };
    match execute_request(&rb) {
        Ok(resp) => {
            let value = into_value(cx, resp)?;
            Ok(result(cx, Ok(value)))
        }
        Err(e) => Ok(result(cx, Err(e.into_message()))),
    }
}

// ── Base64 (minimal, for Basic auth) ───────────────────────────────

fn base64_encode(data: &[u8]) -> String {
    const CHARS: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(data.len().div_ceil(3) * 4);
    for chunk in data.chunks(3) {
        let b0 = chunk[0] as u32;
        let b1 = chunk.get(1).copied().unwrap_or(0) as u32;
        let b2 = chunk.get(2).copied().unwrap_or(0) as u32;
        let n = (b0 << 16) | (b1 << 8) | b2;
        out.push(CHARS[(n >> 18 & 63) as usize] as char);
        out.push(CHARS[(n >> 12 & 63) as usize] as char);
        if chunk.len() > 1 {
            out.push(CHARS[(n >> 6 & 63) as usize] as char);
        } else {
            out.push('=');
        }
        if chunk.len() > 2 {
            out.push(CHARS[(n & 63) as usize] as char);
        } else {
            out.push('=');
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use std::sync::Mutex;

    use super::transport::{HttpRequest, HttpResponse, HttpTransport, set_transport};
    use super::*;

    /// Answers every request with `status` and the request's URL as the
    /// body, keeping the requests it saw.
    struct Fake {
        status: u16,
        seen: Mutex<Vec<HttpRequest>>,
    }

    impl HttpTransport for Fake {
        fn send(&self, request: &HttpRequest) -> Result<HttpResponse, String> {
            lock(&self.seen).push(request.clone());
            Ok(HttpResponse {
                status: self.status,
                status_text: "OK".into(),
                url: request.url.clone(),
                headers: vec![("Content-Range".into(), "bytes 0-1/2".into())],
                body: vec![0, 0xff],
            })
        }
    }

    fn builder(method: &str) -> RequestBuilder {
        RequestBuilder {
            method: method.into(),
            url: "https://example.test/a?x=1".into(),
            headers: vec![("Range".into(), "bytes=0-1".into())],
            body: None,
            content_type: None,
            timeout_secs: None,
            query_params: vec![("q".into(), "a b&c".into())],
        }
    }

    // One test: the transport is process-wide.
    #[test]
    fn requests_go_through_the_transport() {
        let _lock = super::transport::TEST_LOCK
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let fake = std::sync::Arc::new(Fake {
            status: 206,
            seen: Mutex::new(Vec::new()),
        });
        set_transport(fake.clone());

        let resp = execute_request(&builder("GET")).unwrap();
        assert_eq!(resp.status, 206);
        assert_eq!(*resp.body, vec![0, 0xff]);
        let mut post = builder("POST");
        post.content_type = Some("application/json".into());
        execute_request(&post).unwrap();
        {
            let seen = lock(&fake.seen);
            assert_eq!(seen[0].url, "https://example.test/a?x=1&q=a%20b%26c");
            assert_eq!(seen[0].headers, vec![("Range".into(), "bytes=0-1".into())]);
            assert_eq!(seen[0].body, None);
            assert_eq!(seen[0].timeout_secs, 30);
            assert_eq!(seen[1].body, Some(Arc::default()));
            assert!(
                seen[1]
                    .headers
                    .contains(&("content-type".into(), "application/json".into()))
            );
        }

        set_transport(std::sync::Arc::new(Fake {
            status: 404,
            seen: Mutex::new(Vec::new()),
        }));
        let not_found = execute_request(&builder("GET")).unwrap();
        assert_eq!(not_found.status, 404);
        assert_eq!(*not_found.body, vec![0, 0xff]);
    }
}
