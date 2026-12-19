//! HTTP response host type, response builders, and handler return-value
//! conversion.

use crate::json;
use bytes::Bytes;
use http::StatusCode;
use http::header::{HeaderName, HeaderValue};
use levitas_plugin::abi::{
    LV_TAG_BOOL, LV_TAG_BYTES, LV_TAG_ERROR, LV_TAG_FLOAT, LV_TAG_HOST, LV_TAG_INT, LV_TAG_LIST,
    LV_TAG_MAP, LV_TAG_NONE, LV_TAG_STRING,
};
use levitas_plugin::{Context, Error, HostType, NativeResult, Value, arity};
use std::collections::hash_map::DefaultHasher;
use std::hash::{Hash, Hasher};
use std::sync::Arc;

pub const CONTENT_TYPE_TEXT: &str = "text/plain; charset=utf-8";
pub const CONTENT_TYPE_HTML: &str = "text/html; charset=utf-8";
pub const CONTENT_TYPE_JSON: &str = "application/json; charset=utf-8";
pub const CONTENT_TYPE_BYTES: &str = "application/octet-stream";

/// Plain response data independent of the Levitas engine, used by both the
/// host type methods and the HTTP server bridge.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ResponseData {
    pub status: u16,
    pub headers: Vec<(String, String)>,
    pub body: Bytes,
}

impl ResponseData {
    pub fn empty(status: u16) -> Self {
        ResponseData {
            status,
            headers: Vec::new(),
            body: Bytes::new(),
        }
    }

    pub fn text(status: u16, body: impl Into<String>) -> Self {
        let mut response = Self::empty(status);
        response
            .headers
            .push(("content-type".to_string(), CONTENT_TYPE_TEXT.to_string()));
        response.body = Bytes::from(body.into().into_bytes());
        response
    }

    pub fn json(status: u16, value: &Value) -> Result<Self, Error> {
        let body = json::json_stringify(value)?;
        let mut response = Self::empty(status);
        response
            .headers
            .push(("content-type".to_string(), CONTENT_TYPE_JSON.to_string()));
        response.body = Bytes::from(body);
        Ok(response)
    }

    /// Set (or replace) a header, validating header name and value.
    pub fn set_header(&mut self, name: &str, value: &str) -> Result<(), String> {
        let parsed_name = HeaderName::from_bytes(name.as_bytes())
            .map_err(|_| format!("invalid header name '{}'", name))?;
        let parsed_value = HeaderValue::from_str(value)
            .map_err(|_| format!("invalid header value for '{}'", parsed_name.as_str()))?;
        let key = parsed_name.as_str().to_ascii_lowercase();
        let stored = String::from_utf8_lossy(parsed_value.as_bytes()).into_owned();
        if let Some(existing) = self.headers.iter_mut().find(|(header, _)| header == &key) {
            existing.1 = stored;
        } else {
            self.headers.push((key, stored));
        }
        Ok(())
    }

    pub fn with_header(mut self, name: &str, value: &str) -> Result<Self, String> {
        self.set_header(name, value)?;
        Ok(self)
    }

    pub fn get_header(&self, name: &str) -> Option<&str> {
        let key = name.to_ascii_lowercase();
        self.headers
            .iter()
            .find(|(header, _)| header == &key)
            .map(|(_, value)| value.as_str())
    }
}

/// Validate an integer status code and convert it to u16.
pub fn validate_status(code: i64) -> Result<u16, String> {
    if !(0..=u16::MAX as i64).contains(&code) {
        return Err(format!("invalid HTTP status code {}", code));
    }
    let code = code as u16;
    StatusCode::from_u16(code).map_err(|_| format!("invalid HTTP status code {}", code))?;
    Ok(code)
}

/// Extract bytes from a Levitas bytes or string value.
pub fn bytes_from_value(value: &Value) -> Result<Vec<u8>, Error> {
    match value.tag() {
        LV_TAG_BYTES => value.as_bytes_vec(),
        LV_TAG_STRING => Ok(value.as_str()?.as_bytes().to_vec()),
        _ => Err(Error::type_error(format!(
            "expected bytes or string, got {}",
            value.type_name()
        ))),
    }
}

pub fn text_response(body: &str) -> ResponseData {
    ResponseData::text(200, body.to_string())
}

pub fn html_response(body: &str) -> ResponseData {
    let mut response = ResponseData::empty(200);
    response
        .headers
        .push(("content-type".to_string(), CONTENT_TYPE_HTML.to_string()));
    response.body = Bytes::from(body.as_bytes().to_vec());
    response
}

pub fn json_response(value: &Value) -> Result<ResponseData, Error> {
    ResponseData::json(200, value)
}

pub fn bytes_response(value: &Value) -> Result<ResponseData, Error> {
    let bytes = bytes_from_value(value)?;
    let mut response = ResponseData::empty(200);
    response
        .headers
        .push(("content-type".to_string(), CONTENT_TYPE_BYTES.to_string()));
    response.body = Bytes::from(bytes);
    Ok(response)
}

pub fn redirect_response(location: &str, code: u16) -> Result<ResponseData, Error> {
    let mut response = ResponseData::empty(code);
    response
        .set_header("location", location)
        .map_err(Error::value)?;
    Ok(response)
}

/// Owned Levitas host value wrapping response data.
#[derive(Clone)]
pub struct Response {
    data: Arc<ResponseData>,
}

impl Response {
    pub fn new(data: ResponseData) -> Self {
        Response {
            data: Arc::new(data),
        }
    }

    pub fn data(&self) -> &ResponseData {
        &self.data
    }
}

/// Wrap response data as a Levitas host value.
pub fn wrap_response(ctx: &mut Context, data: ResponseData) -> Result<Value, Error> {
    ctx.wrap_host(Response::new(data))
}

/// Convert a handler's return value into an HTTP response.
///
/// Accepted shapes:
/// - a `response` host value (as built by `levitate.text`, etc.)
/// - `none` -> 200 with an empty body
/// - string -> 200 text/plain
/// - bytes -> 200 application/octet-stream
/// - bool / int / float / list / map -> 200 JSON
pub fn value_to_response(ctx: &mut Context, value: &Value) -> Result<ResponseData, Error> {
    match value.tag() {
        LV_TAG_HOST => {
            let response = ctx.host_ref::<Response>(value)?;
            Ok(response.data().clone())
        }
        LV_TAG_NONE => Ok(ResponseData::empty(200)),
        LV_TAG_STRING => Ok(text_response(value.as_str()?)),
        LV_TAG_BYTES => {
            let mut response = ResponseData::empty(200);
            response
                .headers
                .push(("content-type".to_string(), CONTENT_TYPE_BYTES.to_string()));
            response.body = Bytes::from(value.as_bytes_vec()?);
            Ok(response)
        }
        LV_TAG_BOOL | LV_TAG_INT | LV_TAG_FLOAT | LV_TAG_LIST | LV_TAG_MAP => json_response(value),
        LV_TAG_ERROR => Err(Error::new(
            "value",
            "cannot build an HTTP response from an error value",
        )),
        _ => Err(Error::type_error(format!(
            "handler must return a response, string, bytes, JSON data, or none; got {}",
            value.type_name()
        ))),
    }
}

pub fn response_type() -> HostType<Response> {
    HostType::new("response")
        .display(response_display)
        .value_equality(response_eq, response_hash)
        .read_only_method("with_status", arity::exact(1), response_with_status)
        .read_only_method("with_header", arity::exact(2), response_with_header)
        .read_only_method(
            "with_content_type",
            arity::exact(1),
            response_with_content_type,
        )
        .read_only_method("with_body", arity::exact(1), response_with_body)
        .read_only_method("with_text", arity::exact(1), response_with_text)
        .read_only_method("with_html", arity::exact(1), response_with_html)
        .read_only_method("with_json", arity::exact(1), response_with_json)
        .read_only_method("with_bytes", arity::exact(1), response_with_bytes)
        .property("status", response_property_status)
        .property("headers", response_property_headers)
        .property("body", response_property_body)
        .property("text", response_property_text)
        .property("content_type", response_property_content_type)
}

fn response_display(response: &Response) -> String {
    let data = response.data();
    match data.get_header("content-type") {
        Some(content_type) => format!(
            "response({} {}, {} bytes)",
            data.status,
            content_type,
            data.body.len()
        ),
        None => format!("response({}, {} bytes)", data.status, data.body.len()),
    }
}

fn response_eq(a: &Response, b: &Response) -> bool {
    a.data == b.data
}

fn response_hash(response: &Response) -> u64 {
    let mut hasher = DefaultHasher::new();
    response.data.status.hash(&mut hasher);
    response.data.headers.hash(&mut hasher);
    response.data.body.hash(&mut hasher);
    hasher.finish()
}

fn next_response(ctx: &mut Context, data: ResponseData) -> Result<Value, Error> {
    wrap_response(ctx, data)
}

fn response_with_status(ctx: &mut Context, response: &Response, args: &[Value]) -> NativeResult {
    let code = validate_status(args[0].as_int()?).map_err(Error::value)?;
    let mut data = response.data().clone();
    data.status = code;
    next_response(ctx, data)
}

fn response_with_header(ctx: &mut Context, response: &Response, args: &[Value]) -> NativeResult {
    let name = args[0].as_str()?;
    let value = args[1].as_str()?;
    let data = response
        .data()
        .clone()
        .with_header(name, value)
        .map_err(Error::value)?;
    next_response(ctx, data)
}

fn response_with_content_type(
    ctx: &mut Context,
    response: &Response,
    args: &[Value],
) -> NativeResult {
    let content_type = args[0].as_str()?;
    let data = response
        .data()
        .clone()
        .with_header("content-type", content_type)
        .map_err(Error::value)?;
    next_response(ctx, data)
}

fn response_with_body(ctx: &mut Context, response: &Response, args: &[Value]) -> NativeResult {
    let text = args[0].as_str()?;
    let mut data = response.data().clone();
    data.body = Bytes::from(text.as_bytes().to_vec());
    next_response(ctx, data)
}

fn with_text_like(
    ctx: &mut Context,
    response: &Response,
    args: &[Value],
    content_type: &'static str,
) -> NativeResult {
    let text = args[0].as_str()?;
    let mut data = response.data().clone();
    data.set_header("content-type", content_type)
        .map_err(Error::value)?;
    data.body = Bytes::from(text.as_bytes().to_vec());
    next_response(ctx, data)
}

fn response_with_text(ctx: &mut Context, response: &Response, args: &[Value]) -> NativeResult {
    with_text_like(ctx, response, args, CONTENT_TYPE_TEXT)
}

fn response_with_html(ctx: &mut Context, response: &Response, args: &[Value]) -> NativeResult {
    with_text_like(ctx, response, args, CONTENT_TYPE_HTML)
}

fn response_with_json(ctx: &mut Context, response: &Response, args: &[Value]) -> NativeResult {
    let body = json::json_stringify(&args[0])?;
    let mut data = response.data().clone();
    data.set_header("content-type", CONTENT_TYPE_JSON)
        .map_err(Error::value)?;
    data.body = Bytes::from(body);
    next_response(ctx, data)
}

fn response_with_bytes(ctx: &mut Context, response: &Response, args: &[Value]) -> NativeResult {
    let bytes = bytes_from_value(&args[0])?;
    let mut data = response.data().clone();
    data.set_header("content-type", CONTENT_TYPE_BYTES)
        .map_err(Error::value)?;
    data.body = Bytes::from(bytes);
    next_response(ctx, data)
}

fn response_property_status(ctx: &mut Context, response: &Response) -> NativeResult {
    let _ = ctx;
    Ok(Value::int(response.data().status as i64))
}

fn response_property_headers(ctx: &mut Context, response: &Response) -> NativeResult {
    let entries: Vec<(Value, Value)> = response
        .data()
        .headers
        .iter()
        .map(|(name, value)| (Value::str(name), Value::str(value)))
        .collect();
    ctx.map(entries)
}

fn response_property_body(ctx: &mut Context, response: &Response) -> NativeResult {
    let _ = ctx;
    Ok(Value::bytes(response.data().body.as_ref()))
}

fn response_property_text(ctx: &mut Context, response: &Response) -> NativeResult {
    let _ = ctx;
    Ok(Value::str(&String::from_utf8_lossy(
        response.data().body.as_ref(),
    )))
}

fn response_property_content_type(ctx: &mut Context, response: &Response) -> NativeResult {
    let _ = ctx;
    match response.data().get_header("content-type") {
        Some(content_type) => Ok(Value::str(content_type)),
        None => Ok(Value::none()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn header_validation_and_replacement() {
        let mut response = ResponseData::empty(200);
        response.set_header("X-Test", "one").unwrap();
        response.set_header("x-test", "two").unwrap();
        assert_eq!(
            response.headers,
            vec![("x-test".to_string(), "two".to_string())]
        );
        assert!(response.set_header("bad name", "v").is_err());
        assert!(response.set_header("x-test", "bad\r\nvalue").is_err());
        assert_eq!(response.get_header("X-TEST"), Some("two"));
    }

    #[test]
    fn status_validation() {
        assert_eq!(validate_status(200).unwrap(), 200);
        assert_eq!(validate_status(404).unwrap(), 404);
        assert!(validate_status(99).is_err());
        assert!(validate_status(-1).is_err());
        assert!(validate_status(100_000).is_err());
    }

    #[test]
    fn text_constructor_sets_content_type() {
        let text = text_response("hi");
        assert_eq!(text.status, 200);
        assert_eq!(text.get_header("content-type"), Some(CONTENT_TYPE_TEXT));
        assert_eq!(&text.body[..], b"hi");
    }
}
