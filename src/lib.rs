//! # Levitate
//!
//! A hyper-powered HTTP server framework for the [Levitas](../../Levitas)
//! language, delivered as a dynamic native plugin through the Levitas plugin
//! ABI v1 (`lv_plugin_entry_v1`).
//!
//! Levitas scripts import the module as `levitate`:
//!
//! ```levitas
//! import levitate
//!
//! app = levitate.app()
//! app.get("/", function(req) {
//!     return levitate.text("Hello from Levitate!")
//! })
//! app.get("/users/:id", function(req) {
//!     return levitate.json({"id": req.param("id")})
//! })
//! levitate.serve(app, "127.0.0.1:3000")
//! ```
//!
//! The crate builds as a `cdylib`. Levitas resolves `import levitate` to
//! `<project-root>/src/levitate.dll` (Windows), `liblevitate.so` (Linux), or
//! `liblevitate.dylib` (macOS). The plugin implements the C ABI entry point
//! via `levitas_plugin::export_module!`; hyper and tokio provide the HTTP
//! transport underneath.

mod app;
mod async_server;
mod json;
mod request;
mod response;
mod router;
mod server;

use crate::app::{App, app_type};
use crate::async_server::server_type;
use crate::request::request_type;
use crate::response::{
    ResponseData, bytes_response, html_response, json_response, redirect_response, response_type,
    text_response, validate_status, wrap_response,
};
use levitas_plugin::{Context, Error, NativeResult, Value, arity, export_module};

fn api_app(ctx: &mut Context, _args: &[Value]) -> NativeResult {
    ctx.wrap_host(App::new())
}

fn api_serve(ctx: &mut Context, args: &[Value]) -> NativeResult {
    let app = ctx.host_ref::<App>(&args[0])?.clone();
    server::serve_with_args(ctx, &app, &args[1..])
}

fn api_bind(ctx: &mut Context, args: &[Value]) -> NativeResult {
    let app = ctx.host_ref::<App>(&args[0])?.clone();
    async_server::bind_with_args(ctx, &app, &args[1..])
}

fn api_text(ctx: &mut Context, args: &[Value]) -> NativeResult {
    let body = args[0].as_str()?;
    wrap_response(ctx, text_response(body))
}

fn api_html(ctx: &mut Context, args: &[Value]) -> NativeResult {
    let body = args[0].as_str()?;
    wrap_response(ctx, html_response(body))
}

fn api_json(ctx: &mut Context, args: &[Value]) -> NativeResult {
    let response = json_response(&args[0])?;
    wrap_response(ctx, response)
}

fn api_bytes(ctx: &mut Context, args: &[Value]) -> NativeResult {
    let response = bytes_response(&args[0])?;
    wrap_response(ctx, response)
}

fn api_status(ctx: &mut Context, args: &[Value]) -> NativeResult {
    let code = validate_status(args[0].as_int()?).map_err(Error::value)?;
    wrap_response(ctx, ResponseData::empty(code))
}

fn api_redirect(ctx: &mut Context, args: &[Value]) -> NativeResult {
    let location = args[0].as_str()?;
    let code = if args.len() >= 2 {
        validate_status(args[1].as_int()?).map_err(Error::value)?
    } else {
        302
    };
    if !(300..=399).contains(&code) {
        return Err(Error::new(
            "value",
            format!("redirect status must be in 300..=399, got {}", code),
        ));
    }
    wrap_response(ctx, redirect_response(location, code)?)
}

fn version_const(_ctx: &mut Context) -> NativeResult {
    Ok(Value::str(env!("CARGO_PKG_VERSION")))
}

export_module! {
    name = "levitate",
    functions = {
        "app" => arity::exact(0) => api_app,
        "serve" => arity::range(2, Some(3)) => api_serve,
        "bind" => arity::range(2, Some(3)) => api_bind,
        "text" => arity::exact(1) => api_text,
        "html" => arity::exact(1) => api_html,
        "json" => arity::exact(1) => api_json,
        "bytes" => arity::exact(1) => api_bytes,
        "status" => arity::exact(1) => api_status,
        "redirect" => arity::range(1, Some(2)) => api_redirect,
    },
    constants = {
        "VERSION" => version_const,
    },
    host_types = [app_type, request_type, response_type, server_type],
}
