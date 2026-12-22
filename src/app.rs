//! Application/router host type: route registration, middleware hooks,
//! fallback handlers, nesting, and route inspection.

use crate::async_server;
use crate::request::{DispatchTarget, Request};
use crate::router::{RouteMeta, RoutePattern, Segment, parse_pattern};
use crate::server;
use levitas_plugin::abi::LV_TAG_FUNCTION;
use levitas_plugin::{Callback, Context, Error, HostType, NativeResult, Value, arity};
use std::sync::{Arc, Mutex, MutexGuard};

/// One registered route: method + pattern + handler callback plus scoped
/// middleware inherited from nested routers at nest time.
#[derive(Clone)]
pub struct Route {
    pub method: String,
    pub pattern: RoutePattern,
    pub handler: Callback,
    /// Strong callable handle used by the script-driven async server loop
    /// (`app.handle(req)` returns an awaitable task via `task_scope`).
    pub handler_value: Value,
    /// Inner before hooks in execution order (outer nested scope first).
    pub inner_before: Vec<Callback>,
    /// Inner after hooks in execution order (inner first, outer last).
    pub inner_after: Vec<Callback>,
}

impl RouteMeta for Route {
    fn method(&self) -> &str {
        &self.method
    }

    fn pattern(&self) -> &RoutePattern {
        &self.pattern
    }
}

pub struct RouterState {
    pub routes: Vec<Route>,
    pub before: Vec<Callback>,
    pub after: Vec<Callback>,
    pub fallback: Option<Callback>,
    pub fallback_value: Option<Value>,
}

/// Shared router state. Cloning an `App` wraps the same state.
#[derive(Clone)]
pub struct App {
    state: Arc<Mutex<RouterState>>,
}

#[derive(Clone)]
pub struct RouterSnapshot {
    pub routes: Vec<Route>,
    pub before: Vec<Callback>,
    pub after: Vec<Callback>,
    pub fallback: Option<Callback>,
    pub fallback_value: Option<Value>,
}

fn lock_state(state: &Mutex<RouterState>) -> MutexGuard<'_, RouterState> {
    state
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

impl App {
    pub fn new() -> Self {
        App {
            state: Arc::new(Mutex::new(RouterState {
                routes: Vec::new(),
                before: Vec::new(),
                after: Vec::new(),
                fallback: None,
                fallback_value: None,
            })),
        }
    }

    pub fn snapshot(&self) -> RouterSnapshot {
        let state = lock_state(&self.state);
        RouterSnapshot {
            routes: state.routes.clone(),
            before: state.before.clone(),
            after: state.after.clone(),
            fallback: state.fallback.clone(),
            fallback_value: state.fallback_value.clone(),
        }
    }
}

fn normalize_method(raw: &str) -> Result<String, Error> {
    if raw.is_empty() {
        return Err(Error::new("value", "HTTP method cannot be empty"));
    }
    let token_chars = |c: char| {
        c.is_ascii_alphanumeric()
            || matches!(
                c,
                '!' | '#'
                    | '$'
                    | '%'
                    | '&'
                    | '\''
                    | '*'
                    | '+'
                    | '-'
                    | '.'
                    | '^'
                    | '_'
                    | '`'
                    | '|'
                    | '~'
            )
    };
    if !raw.chars().all(token_chars) {
        return Err(Error::value(format!("invalid HTTP method '{}'", raw)));
    }
    Ok(raw.to_ascii_uppercase())
}

fn callable_callback(ctx: &mut Context, value: &Value, what: &str) -> Result<Callback, Error> {
    if value.tag() != LV_TAG_FUNCTION {
        return Err(Error::type_error(format!(
            "{} must be a function, got {}",
            what,
            value.type_name()
        )));
    }
    ctx.callback(value)
}

fn return_app(ctx: &mut Context, app: &App) -> NativeResult {
    ctx.wrap_host(App {
        state: app.state.clone(),
    })
}

fn upsert_route(state: &mut RouterState, route: Route) {
    if let Some(existing) = state.routes.iter_mut().find(|existing| {
        existing.method == route.method && existing.pattern.raw == route.pattern.raw
    }) {
        *existing = route;
    } else {
        state.routes.push(route);
    }
}

fn register(
    ctx: &mut Context,
    app: &App,
    method: String,
    pattern_text: &str,
    handler: &Value,
    inner_before: Vec<Callback>,
    inner_after: Vec<Callback>,
) -> Result<Value, Error> {
    let pattern = parse_pattern(pattern_text).map_err(Error::value)?;
    let callback = callable_callback(ctx, handler, "handler")?;
    let route = Route {
        method,
        pattern,
        handler: callback,
        handler_value: handler.clone(),
        inner_before,
        inner_after,
    };
    {
        let mut state = lock_state(&app.state);
        upsert_route(&mut state, route);
    }
    return_app(ctx, app)
}

fn register_fixed(ctx: &mut Context, app: &App, args: &[Value], method: &str) -> NativeResult {
    let pattern_text = args[0].as_str()?;
    register(
        ctx,
        app,
        method.to_string(),
        pattern_text,
        &args[1],
        Vec::new(),
        Vec::new(),
    )
}

fn app_get(ctx: &mut Context, app: &App, args: &[Value]) -> NativeResult {
    register_fixed(ctx, app, args, "GET")
}
fn app_post(ctx: &mut Context, app: &App, args: &[Value]) -> NativeResult {
    register_fixed(ctx, app, args, "POST")
}
fn app_put(ctx: &mut Context, app: &App, args: &[Value]) -> NativeResult {
    register_fixed(ctx, app, args, "PUT")
}
fn app_patch(ctx: &mut Context, app: &App, args: &[Value]) -> NativeResult {
    register_fixed(ctx, app, args, "PATCH")
}
fn app_delete(ctx: &mut Context, app: &App, args: &[Value]) -> NativeResult {
    register_fixed(ctx, app, args, "DELETE")
}
fn app_head(ctx: &mut Context, app: &App, args: &[Value]) -> NativeResult {
    register_fixed(ctx, app, args, "HEAD")
}
fn app_options(ctx: &mut Context, app: &App, args: &[Value]) -> NativeResult {
    register_fixed(ctx, app, args, "OPTIONS")
}

fn app_route(ctx: &mut Context, app: &App, args: &[Value]) -> NativeResult {
    let method = normalize_method(args[0].as_str()?)?;
    let pattern_text = args[1].as_str()?;
    register(
        ctx,
        app,
        method,
        pattern_text,
        &args[2],
        Vec::new(),
        Vec::new(),
    )
}

fn app_before(ctx: &mut Context, app: &App, args: &[Value]) -> NativeResult {
    let callback = callable_callback(ctx, &args[0], "middleware")?;
    {
        let mut state = lock_state(&app.state);
        state.before.push(callback);
    }
    return_app(ctx, app)
}

fn app_after(ctx: &mut Context, app: &App, args: &[Value]) -> NativeResult {
    let callback = callable_callback(ctx, &args[0], "middleware")?;
    {
        let mut state = lock_state(&app.state);
        state.after.push(callback);
    }
    return_app(ctx, app)
}

fn app_fallback(ctx: &mut Context, app: &App, args: &[Value]) -> NativeResult {
    let callback = callable_callback(ctx, &args[0], "fallback handler")?;
    {
        let mut state = lock_state(&app.state);
        state.fallback = Some(callback);
        state.fallback_value = Some(args[0].clone());
    }
    return_app(ctx, app)
}

fn combine_prefix(prefix: &str, route: &str) -> String {
    if prefix == "/" {
        return route.to_string();
    }
    if route == "/" {
        return prefix.to_string();
    }
    format!("{}{}", prefix, route)
}

fn merge_nested(
    ctx: &mut Context,
    app: &App,
    prefix_text: &str,
    other: &Value,
) -> Result<Value, Error> {
    let prefix_pattern = parse_pattern(prefix_text).map_err(Error::value)?;
    if prefix_pattern
        .segments
        .iter()
        .any(|segment| !matches!(segment, Segment::Static(_)))
    {
        return Err(Error::value(format!(
            "nest prefix must be a static path, got '{}'",
            prefix_text
        )));
    }
    let other_state = {
        let other_app = ctx.host_ref::<App>(other)?;
        other_app.state.clone()
    };
    let (other_routes, other_before, other_after) = {
        let guard = lock_state(&other_state);
        (
            guard.routes.clone(),
            guard.before.clone(),
            guard.after.clone(),
        )
    };
    let other_after_exec: Vec<Callback> = other_after.iter().rev().cloned().collect();
    let mut merged = Vec::with_capacity(other_routes.len());
    for route in other_routes {
        let combined = combine_prefix(&prefix_pattern.raw, &route.pattern.raw);
        let pattern = parse_pattern(&combined)
            .map_err(|message| Error::host(format!("invalid nested route pattern: {}", message)))?;
        let mut inner_before = Vec::with_capacity(other_before.len() + route.inner_before.len());
        inner_before.extend(other_before.iter().cloned());
        inner_before.extend(route.inner_before.iter().cloned());
        let mut inner_after = Vec::with_capacity(route.inner_after.len() + other_after_exec.len());
        inner_after.extend(route.inner_after.iter().cloned());
        inner_after.extend(other_after_exec.iter().cloned());
        merged.push(Route {
            method: route.method,
            pattern,
            handler: route.handler,
            handler_value: route.handler_value,
            inner_before,
            inner_after,
        });
    }
    {
        let mut state = lock_state(&app.state);
        for route in merged {
            upsert_route(&mut state, route);
        }
    }
    return_app(ctx, app)
}

fn app_nest(ctx: &mut Context, app: &App, args: &[Value]) -> NativeResult {
    let prefix = args[0].as_str()?.to_string();
    merge_nested(ctx, app, &prefix, &args[1])
}

fn app_merge(ctx: &mut Context, app: &App, args: &[Value]) -> NativeResult {
    let other = &args[0];
    merge_nested(ctx, app, "/", other)
}

fn app_routes(ctx: &mut Context, app: &App, _args: &[Value]) -> NativeResult {
    let routes = {
        let state = lock_state(&app.state);
        state
            .routes
            .iter()
            .map(|route| (route.method.clone(), route.pattern.raw.clone()))
            .collect::<Vec<_>>()
    };
    let mut items = Vec::with_capacity(routes.len());
    for (method, path) in routes {
        let entry = ctx.map(vec![
            (Value::str("method"), Value::str(&method)),
            (Value::str("path"), Value::str(&path)),
        ])?;
        items.push(entry);
    }
    Ok(Value::list(items))
}

fn app_serve(ctx: &mut Context, app: &App, args: &[Value]) -> NativeResult {
    server::serve_with_args(ctx, app, args)
}

/// Return an awaitable task for the request's terminal handler (or fallback).
/// `task_scope` adopts an async handler's returned task automatically, so
/// `await app.handle(req)` works uniformly for sync and async handlers.
fn app_handle(ctx: &mut Context, _app: &App, args: &[Value]) -> NativeResult {
    let request = ctx.host_ref::<Request>(&args[0])?;
    let target = request.dispatch();
    match target {
        DispatchTarget::Handler(callable) | DispatchTarget::Fallback(callable) => {
            let callable = callable.clone();
            ctx.task_scope(&callable, &[args[0].clone()], false)
        }
        DispatchTarget::Precomputed => ctx.task_yield_now(),
    }
}

fn app_bind(ctx: &mut Context, app: &App, args: &[Value]) -> NativeResult {
    async_server::bind_with_args(ctx, app, args)
}

fn app_display(app: &App) -> String {
    let count = lock_state(&app.state).routes.len();
    format!("app({} route{})", count, if count == 1 { "" } else { "s" })
}

fn app_eq(a: &App, b: &App) -> bool {
    Arc::ptr_eq(&a.state, &b.state)
}

fn app_hash(app: &App) -> u64 {
    Arc::as_ptr(&app.state) as usize as u64
}

pub fn app_type() -> HostType<App> {
    HostType::new("app")
        .display(app_display)
        .value_equality(app_eq, app_hash)
        .mutating_method("get", arity::exact(2), app_get)
        .mutating_method("post", arity::exact(2), app_post)
        .mutating_method("put", arity::exact(2), app_put)
        .mutating_method("patch", arity::exact(2), app_patch)
        .mutating_method("delete", arity::exact(2), app_delete)
        .mutating_method("head", arity::exact(2), app_head)
        .mutating_method("options", arity::exact(2), app_options)
        .mutating_method("route", arity::exact(3), app_route)
        .mutating_method("before", arity::exact(1), app_before)
        .mutating_method("after", arity::exact(1), app_after)
        .mutating_method("fallback", arity::exact(1), app_fallback)
        .mutating_method("nest", arity::exact(2), app_nest)
        .mutating_method("merge", arity::exact(1), app_merge)
        .read_only_method("routes", arity::exact(0), app_routes)
        .read_only_method("handle", arity::exact(1), app_handle)
        .mutating_method("serve", arity::range(1, Some(2)), app_serve)
        .read_only_method("bind", arity::range(1, Some(2)), app_bind)
}
