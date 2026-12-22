//! HTTP request host type: immutable view of the incoming request passed to
//! middleware, handlers, and fallback functions.

use crate::json;
use crate::router::{decode_request_segments, normalize_request_path};
use bytes::Bytes;
use levitas_plugin::{Context, Error, HostType, NativeResult, Value, arity};
use std::cell::RefCell;
use std::rc::Rc;
use std::sync::Arc;

/// Owned request data independent of the Levitas engine.
#[derive(Clone, Debug)]
pub struct RequestData {
    pub method: String,
    pub raw_path: String,
    pub path: String,
    pub segments: Vec<String>,
    pub query_string: String,
    pub query_pairs: Vec<(String, String)>,
    pub headers: Vec<(String, String)>,
    pub body: Bytes,
    pub params: Vec<(String, String)>,
    pub remote_addr: String,
}

impl RequestData {
    pub fn new(
        method: String,
        raw_path: String,
        query_string: String,
        headers: Vec<(String, String)>,
        body: Bytes,
        remote_addr: String,
    ) -> Self {
        let segments = decode_request_segments(&raw_path);
        let path = normalize_request_path(&segments);
        let query_pairs: Vec<(String, String)> = form_urlencoded::parse(query_string.as_bytes())
            .map(|(key, value)| (key.into_owned(), value.into_owned()))
            .collect();
        RequestData {
            method,
            raw_path,
            path,
            segments,
            query_string,
            query_pairs,
            headers,
            body,
            params: Vec::new(),
            remote_addr,
        }
    }
}

/// What `app.handle(req)` should dispatch for a request prepared by the
/// script-driven async server loop.
#[derive(Clone)]
pub enum DispatchTarget {
    Handler(Value),
    Fallback(Value),
    Precomputed,
}

type DispatchSlot = Rc<RefCell<DispatchTarget>>;

/// Owned Levitas host value wrapping request data.
#[derive(Clone)]
pub struct Request {
    data: Arc<RequestData>,
    id: i64,
    dispatch: DispatchSlot,
}

impl Request {
    /// Request value used by the blocking `serve` pipeline (no async reply id).
    pub fn new(data: RequestData) -> Self {
        Request {
            data: Arc::new(data),
            id: 0,
            dispatch: Rc::new(RefCell::new(DispatchTarget::Precomputed)),
        }
    }

    /// Request value handed to script code by `await server.next()`.
    pub fn with_dispatch(data: RequestData, id: i64, target: DispatchTarget) -> Self {
        Request {
            data: Arc::new(data),
            id,
            dispatch: Rc::new(RefCell::new(target)),
        }
    }

    pub fn data(&self) -> &RequestData {
        &self.data
    }

    pub fn id(&self) -> i64 {
        self.id
    }

    pub fn dispatch(&self) -> DispatchTarget {
        self.dispatch.borrow().clone()
    }

    /// Mark a short-circuited/precomputed request so `app.handle(req)`
    /// resolves without invoking a terminal handler.
    pub fn precompute(&self) {
        *self.dispatch.borrow_mut() = DispatchTarget::Precomputed;
    }
}

pub fn request_type() -> HostType<Request> {
    HostType::new("request")
        .display(request_display)
        .read_only_method("param", arity::exact(1), request_param)
        .read_only_method("query_param", arity::exact(1), request_query_param)
        .read_only_method("query_all", arity::exact(1), request_query_all)
        .read_only_method("header", arity::exact(1), request_header)
        .read_only_method("text", arity::exact(0), request_text)
        .read_only_method("json", arity::exact(0), request_json)
        .read_only_method("form", arity::exact(0), request_form)
        .read_only_method("bytes", arity::exact(0), request_bytes)
        .property("method", request_property_method)
        .property("path", request_property_path)
        .property("raw_path", request_property_raw_path)
        .property("query_string", request_property_query_string)
        .property("query", request_property_query)
        .property("headers", request_property_headers)
        .property("params", request_property_params)
        .property("body", request_property_body)
        .property("remote_addr", request_property_remote_addr)
        .property("id", request_property_id)
}

fn request_display(request: &Request) -> String {
    format!("request({} {})", request.data().method, request.data().path)
}

fn first_wins(pairs: &[(String, String)]) -> Vec<(String, String)> {
    let mut unique: Vec<(String, String)> = Vec::new();
    for (key, value) in pairs {
        if !unique.iter().any(|(existing, _)| existing == key) {
            unique.push((key.clone(), value.clone()));
        }
    }
    unique
}

fn pairs_to_string_map(ctx: &mut Context, pairs: &[(String, String)]) -> Result<Value, Error> {
    let entries: Vec<(Value, Value)> = pairs
        .iter()
        .map(|(key, value)| (Value::str(key), Value::str(value)))
        .collect();
    ctx.map(entries)
}

fn find_first<'a>(pairs: &'a [(String, String)], key: &str) -> Option<&'a str> {
    pairs
        .iter()
        .find(|(existing, _)| existing == key)
        .map(|(_, value)| value.as_str())
}

fn request_param(ctx: &mut Context, request: &Request, args: &[Value]) -> NativeResult {
    let _ = ctx;
    let name = args[0].as_str()?;
    match find_first(&request.data().params, name) {
        Some(value) => Ok(Value::str(value)),
        None => Ok(Value::none()),
    }
}

fn request_query_param(ctx: &mut Context, request: &Request, args: &[Value]) -> NativeResult {
    let _ = ctx;
    let name = args[0].as_str()?;
    match find_first(&request.data().query_pairs, name) {
        Some(value) => Ok(Value::str(value)),
        None => Ok(Value::none()),
    }
}

fn request_query_all(ctx: &mut Context, request: &Request, args: &[Value]) -> NativeResult {
    let _ = ctx;
    let name = args[0].as_str()?;
    let values: Vec<Value> = request
        .data()
        .query_pairs
        .iter()
        .filter(|(key, _)| key == name)
        .map(|(_, value)| Value::str(value))
        .collect();
    Ok(Value::list(values))
}

fn request_header(ctx: &mut Context, request: &Request, args: &[Value]) -> NativeResult {
    let _ = ctx;
    let name = args[0].as_str()?.to_ascii_lowercase();
    match find_first(&request.data().headers, &name) {
        Some(value) => Ok(Value::str(value)),
        None => Ok(Value::none()),
    }
}

fn request_text(ctx: &mut Context, request: &Request, _args: &[Value]) -> NativeResult {
    let _ = ctx;
    match String::from_utf8(request.data().body.to_vec()) {
        Ok(text) => Ok(Value::str(&text)),
        Err(_) => Err(Error::new("value", "request body is not valid UTF-8")),
    }
}

fn request_json(ctx: &mut Context, request: &Request, _args: &[Value]) -> NativeResult {
    json::parse_json(ctx, request.data().body.as_ref())
}

fn request_form(ctx: &mut Context, request: &Request, _args: &[Value]) -> NativeResult {
    let pairs: Vec<(String, String)> = form_urlencoded::parse(request.data().body.as_ref())
        .map(|(key, value)| (key.into_owned(), value.into_owned()))
        .collect();
    let unique = first_wins(&pairs);
    pairs_to_string_map(ctx, &unique)
}

fn request_bytes(ctx: &mut Context, request: &Request, _args: &[Value]) -> NativeResult {
    let _ = ctx;
    Ok(Value::bytes(request.data().body.as_ref()))
}

fn request_property_method(ctx: &mut Context, request: &Request) -> NativeResult {
    let _ = ctx;
    Ok(Value::str(&request.data().method))
}

fn request_property_path(ctx: &mut Context, request: &Request) -> NativeResult {
    let _ = ctx;
    Ok(Value::str(&request.data().path))
}

fn request_property_raw_path(ctx: &mut Context, request: &Request) -> NativeResult {
    let _ = ctx;
    Ok(Value::str(&request.data().raw_path))
}

fn request_property_query_string(ctx: &mut Context, request: &Request) -> NativeResult {
    let _ = ctx;
    Ok(Value::str(&request.data().query_string))
}

fn request_property_query(ctx: &mut Context, request: &Request) -> NativeResult {
    let unique = first_wins(&request.data().query_pairs);
    pairs_to_string_map(ctx, &unique)
}

fn request_property_headers(ctx: &mut Context, request: &Request) -> NativeResult {
    pairs_to_string_map(ctx, &request.data().headers)
}

fn request_property_params(ctx: &mut Context, request: &Request) -> NativeResult {
    pairs_to_string_map(ctx, &request.data().params)
}

fn request_property_body(ctx: &mut Context, request: &Request) -> NativeResult {
    let _ = ctx;
    Ok(Value::bytes(request.data().body.as_ref()))
}

fn request_property_remote_addr(ctx: &mut Context, request: &Request) -> NativeResult {
    let _ = ctx;
    Ok(Value::str(&request.data().remote_addr))
}

fn request_property_id(ctx: &mut Context, request: &Request) -> NativeResult {
    let _ = ctx;
    Ok(Value::int(request.id()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn request_data_normalizes_path_and_query() {
        let req = RequestData::new(
            "GET".to_string(),
            "/users/Ada%20Lovelace/".to_string(),
            "a=1&b=two+words&a=3".to_string(),
            vec![("accept".to_string(), "*/*".to_string())],
            Bytes::from_static(b"hello"),
            "127.0.0.1:9999".to_string(),
        );
        assert_eq!(req.segments, vec!["users", "Ada Lovelace"]);
        assert_eq!(req.path, "/users/Ada Lovelace");
        assert_eq!(find_first(&req.query_pairs, "a"), Some("1"));
        assert_eq!(find_first(&req.query_pairs, "b"), Some("two words"));
        assert_eq!(first_wins(&req.query_pairs).len(), 2);
    }
}
