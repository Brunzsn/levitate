//! Hyper-backed HTTP server bridge.
//!
//! Tokio + hyper run the network side on worker threads (accepting
//! connections, HTTP/1.1 parsing, keep-alive, body collection, response
//! writing). Every script callback must run on the Levitas isolate thread, so
//! requests are delivered over a channel to the thread blocked inside the
//! synchronous `serve` host call, which invokes script handlers through the
//! active plugin `Context` and sends responses back to hyper.

use crate::app::{App, RouterSnapshot};
use crate::request::{Request, RequestData};
use crate::response::{ResponseData, value_to_response, wrap_response};
use crate::router::{Outcome, resolve};
use bytes::{Bytes, BytesMut};
use http::StatusCode;
use http::header::{CONTENT_LENGTH, HeaderName, HeaderValue};
use http_body_util::{BodyExt, Full};
use hyper::body::Incoming;
use hyper::server::conn::http1;
use hyper::service::service_fn;
use hyper::{Request as HyperRequest, Response as HyperResponse};
use hyper_util::rt::TokioIo;
use levitas_plugin::abi::LV_TAG_NONE;
use levitas_plugin::{Callback, Context, Error, Value};
use std::convert::Infallible;
use std::net::SocketAddr;
use std::sync::mpsc::{self, RecvTimeoutError, Sender};
use std::time::Duration;
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::{oneshot, watch};

pub const DEFAULT_MAX_BODY_BYTES: usize = 2 * 1024 * 1024;

pub(crate) struct ServerOptions {
    pub(crate) max_requests: Option<u64>,
    pub(crate) workers: Option<usize>,
    pub(crate) max_body_bytes: usize,
    pub(crate) on_ready: Option<Callback>,
}

impl Default for ServerOptions {
    fn default() -> Self {
        ServerOptions {
            max_requests: None,
            workers: None,
            max_body_bytes: DEFAULT_MAX_BODY_BYTES,
            on_ready: None,
        }
    }
}

impl ServerOptions {
    pub(crate) fn parse(ctx: &mut Context, value: &Value) -> Result<Self, Error> {
        if value.tag() == levitas_plugin::abi::LV_TAG_NONE {
            return Ok(ServerOptions::default());
        }
        let pairs = value.as_map().map_err(|_| {
            Error::type_error(format!(
                "serve options must be a map, got {}",
                value.type_name()
            ))
        })?;
        let mut options = ServerOptions::default();
        for (key, item) in pairs {
            let key_text = key
                .as_str()
                .map_err(|_| Error::type_error("serve option names must be strings"))?;
            match key_text {
                "max_requests" => {
                    let limit = item.as_int()?;
                    if limit <= 0 {
                        return Err(Error::new(
                            "value",
                            "serve option 'max_requests' must be a positive integer",
                        ));
                    }
                    options.max_requests = Some(limit as u64);
                }
                "workers" => {
                    let count = item.as_int()?;
                    if count <= 0 || count > 1024 {
                        return Err(Error::new(
                            "value",
                            "serve option 'workers' must be between 1 and 1024",
                        ));
                    }
                    options.workers = Some(count as usize);
                }
                "max_body_bytes" => {
                    let limit = item.as_int()?;
                    if limit < 0 {
                        return Err(Error::new(
                            "value",
                            "serve option 'max_body_bytes' must be zero or positive",
                        ));
                    }
                    options.max_body_bytes = limit as usize;
                }
                "on_ready" => {
                    if item.tag() != levitas_plugin::abi::LV_TAG_FUNCTION {
                        return Err(Error::type_error(format!(
                            "serve option 'on_ready' must be a function, got {}",
                            item.type_name()
                        )));
                    }
                    options.on_ready = Some(ctx.callback(&item)?);
                }
                other => {
                    return Err(Error::new(
                        "value",
                        format!("unknown serve option '{}'", other),
                    ));
                }
            }
        }
        Ok(options)
    }
}

struct WorkItem {
    request: RequestData,
    reply: oneshot::Sender<ResponseData>,
}

/// Entry point shared by module `serve(app, address[, options])` and
/// `app.serve(address[, options])`.
pub fn serve_with_args(ctx: &mut Context, app: &App, args: &[Value]) -> Result<Value, Error> {
    let address = args[0].as_str()?.to_string();
    let options = if args.len() >= 2 {
        ServerOptions::parse(ctx, &args[1])?
    } else {
        ServerOptions::default()
    };
    serve(ctx, app, &address, options)
}

pub(crate) fn error_response(status: u16, message: &str) -> ResponseData {
    ResponseData::text(status, message.to_string())
}

pub(crate) fn method_not_allowed_response(allowed: &[String]) -> ResponseData {
    let mut response = ResponseData::text(405, "method not allowed".to_string());
    let _ = response.set_header("allow", &allowed.join(", "));
    response
}

pub(crate) fn auto_options_response(allowed: &[String]) -> ResponseData {
    let mut response = ResponseData::empty(204);
    let _ = response.set_header("allow", &allowed.join(", "));
    response
}

pub(crate) fn status_message(err: &Error) -> String {
    format!("internal server error: {}", err)
}

/// Invoke a terminal handler or fallback and convert its return value (or
/// thrown error) into a response.
fn invoke_terminal(ctx: &mut Context, callback: &Callback, req_value: &Value) -> ResponseData {
    match ctx.invoke(callback, std::slice::from_ref(req_value)) {
        Ok(value) => match value_to_response(ctx, &value) {
            Ok(response) => response,
            Err(err) => error_response(500, &status_message(&err)),
        },
        Err(err) => error_response(500, &status_message(&err)),
    }
}

pub(crate) fn apply_after(
    ctx: &mut Context,
    hook: &Callback,
    req_value: &Value,
    response: ResponseData,
) -> Result<ResponseData, Error> {
    let response_value = wrap_response(ctx, response.clone())?;
    let args = [req_value.clone(), response_value];
    let result = ctx.invoke(hook, &args)?;
    if result.tag() == LV_TAG_NONE {
        Ok(response)
    } else {
        value_to_response(ctx, &result)
    }
}

/// Run the full request pipeline (routing, middleware, handler/fallback,
/// after hooks) on the isolate thread.
fn dispatch_request(
    ctx: &mut Context,
    snapshot: &RouterSnapshot,
    mut request: RequestData,
) -> ResponseData {
    let resolution = resolve(&snapshot.routes, &request.method, &request.segments);
    let (outcome, params, allowed) = match resolution {
        Some(resolution) => (
            Some(resolution.outcome),
            resolution.params,
            resolution.allowed,
        ),
        None => (None, Vec::new(), Vec::new()),
    };
    request.params = params;

    let req_value = match ctx.wrap_host(Request::new(request)) {
        Ok(value) => value,
        Err(err) => return error_response(500, &status_message(&err)),
    };

    let mut response: Option<ResponseData> = None;

    // App-level before hooks run for every request, in registration order.
    for hook in &snapshot.before {
        match ctx.invoke(hook, std::slice::from_ref(&req_value)) {
            Ok(value) => {
                if value.tag() != LV_TAG_NONE {
                    match value_to_response(ctx, &value) {
                        Ok(short_circuit) => response = Some(short_circuit),
                        Err(err) => response = Some(error_response(500, &status_message(&err))),
                    }
                    break;
                }
            }
            Err(err) => {
                response = Some(error_response(500, &status_message(&err)));
                break;
            }
        }
    }

    let mut matched_index: Option<usize> = None;

    if response.is_none() {
        match outcome {
            Some(Outcome::Found { index, .. }) => {
                matched_index = Some(index);
                let route = &snapshot.routes[index];
                for hook in &route.inner_before {
                    match ctx.invoke(hook, std::slice::from_ref(&req_value)) {
                        Ok(value) => {
                            if value.tag() != LV_TAG_NONE {
                                match value_to_response(ctx, &value) {
                                    Ok(short_circuit) => response = Some(short_circuit),
                                    Err(err) => {
                                        response = Some(error_response(500, &status_message(&err)))
                                    }
                                }
                                break;
                            }
                        }
                        Err(err) => {
                            response = Some(error_response(500, &status_message(&err)));
                            break;
                        }
                    }
                }
                if response.is_none() {
                    response = Some(invoke_terminal(ctx, &route.handler, &req_value));
                }
            }
            Some(Outcome::AutoOptions) => {
                response = Some(auto_options_response(&allowed));
            }
            Some(Outcome::MethodNotAllowed) => {
                response = Some(method_not_allowed_response(&allowed));
            }
            None => {
                response = Some(match &snapshot.fallback {
                    Some(fallback) => invoke_terminal(ctx, fallback, &req_value),
                    None => ResponseData::text(404, "not found".to_string()),
                });
            }
        }
    }

    let mut response = response.unwrap_or_else(|| error_response(500, "internal server error"));

    // Scoped inner after hooks (inner-to-outer, already stored in execution order).
    if let Some(index) = matched_index {
        for hook in &snapshot.routes[index].inner_after {
            match apply_after(ctx, hook, &req_value, response) {
                Ok(next) => response = next,
                Err(err) => {
                    response = error_response(500, &status_message(&err));
                    break;
                }
            }
        }
    }

    // App-level after hooks run in reverse registration order (onion order)
    // and apply to every outgoing response, including short-circuits and 404/405/500.
    for hook in snapshot.after.iter().rev() {
        match apply_after(ctx, hook, &req_value, response) {
            Ok(next) => response = next,
            Err(err) => {
                response = error_response(500, &status_message(&err));
                break;
            }
        }
    }

    response
}

/// Build a hyper response from response data, handling HEAD and bodyless statuses.
pub(crate) fn response_to_hyper(
    response: ResponseData,
    request_method: &str,
) -> HyperResponse<Full<Bytes>> {
    let status = StatusCode::from_u16(response.status).unwrap_or(StatusCode::INTERNAL_SERVER_ERROR);
    let status_forbids_body =
        matches!(response.status, 204 | 304) || (100..=199).contains(&response.status);
    let is_head = request_method.eq_ignore_ascii_case("HEAD");
    let body_len = response.body.len();

    let mut builder = HyperResponse::builder().status(status);
    let mut has_content_length = false;
    for (name, value) in &response.headers {
        if name.eq_ignore_ascii_case("content-length") {
            has_content_length = true;
        }
        if let (Ok(header_name), Ok(header_value)) = (
            HeaderName::from_bytes(name.as_bytes()),
            HeaderValue::from_str(value),
        ) {
            builder = builder.header(header_name, header_value);
        }
    }

    let body = if is_head {
        if !status_forbids_body && !has_content_length {
            builder = builder.header(CONTENT_LENGTH, body_len.to_string());
        }
        Bytes::new()
    } else if status_forbids_body {
        Bytes::new()
    } else {
        response.body.clone()
    };

    builder.body(Full::new(body)).unwrap_or_else(|_| {
        HyperResponse::builder()
            .status(StatusCode::INTERNAL_SERVER_ERROR)
            .body(Full::new(Bytes::from_static(b"internal server error")))
            .expect("static fallback response is valid")
    })
}

pub(crate) fn collect_headers(headers: &http::HeaderMap) -> Vec<(String, String)> {
    let mut output: Vec<(String, String)> = Vec::new();
    for (name, value) in headers {
        let key = name.as_str().to_ascii_lowercase();
        if output.iter().any(|(existing, _)| existing == &key) {
            continue;
        }
        output.push((key, String::from_utf8_lossy(value.as_bytes()).into_owned()));
    }
    output
}

/// Read one hyper request into owned data, enforcing the body limit. On
/// failure returns the ready-made 413/400 hyper response.
pub(crate) async fn read_http_request(
    request: HyperRequest<Incoming>,
    peer: String,
    max_body: usize,
) -> Result<(RequestData, String), HyperResponse<Full<Bytes>>> {
    let method = request.method().as_str().to_string();
    let mut raw_path = request.uri().path().to_string();
    if raw_path.is_empty() {
        raw_path.push('/');
    }
    let query_string = request.uri().query().unwrap_or("").to_string();

    let declared_length = request
        .headers()
        .get(CONTENT_LENGTH)
        .and_then(|value| value.to_str().ok())
        .and_then(|text| text.trim().parse::<u64>().ok());
    if max_body > 0 && declared_length.is_some_and(|length| length > max_body as u64) {
        return Err(response_to_hyper(
            error_response(413, "payload too large"),
            &method,
        ));
    }

    let headers = collect_headers(request.headers());

    let mut body = request.into_body();
    let mut buffer = BytesMut::new();
    loop {
        match body.frame().await {
            None => break,
            Some(Ok(frame)) => {
                if let Ok(data) = frame.into_data() {
                    if max_body > 0 && buffer.len() + data.len() > max_body {
                        return Err(response_to_hyper(
                            error_response(413, "payload too large"),
                            &method,
                        ));
                    }
                    buffer.extend_from_slice(&data);
                }
            }
            Some(Err(err)) => {
                return Err(response_to_hyper(
                    error_response(400, &format!("failed to read request body: {}", err)),
                    &method,
                ));
            }
        }
    }

    let request_data = RequestData::new(
        method.clone(),
        raw_path,
        query_string,
        headers,
        Bytes::from(buffer),
        peer,
    );
    Ok((request_data, method))
}

async fn handle_hyper_request(
    request: HyperRequest<Incoming>,
    peer: String,
    work_tx: Sender<WorkItem>,
    max_body: usize,
) -> HyperResponse<Full<Bytes>> {
    let (request_data, method) = match read_http_request(request, peer, max_body).await {
        Ok(parsed) => parsed,
        Err(response) => return response,
    };
    let (reply_tx, reply_rx) = oneshot::channel();
    if work_tx
        .send(WorkItem {
            request: request_data,
            reply: reply_tx,
        })
        .is_err()
    {
        return response_to_hyper(error_response(503, "server is shutting down"), &method);
    }
    match reply_rx.await {
        Ok(response) => response_to_hyper(response, &method),
        Err(_) => response_to_hyper(error_response(503, "server is shutting down"), &method),
    }
}

async fn serve_connection(
    stream: TcpStream,
    peer: SocketAddr,
    work_tx: Sender<WorkItem>,
    mut shutdown_rx: watch::Receiver<bool>,
    max_body: usize,
) {
    let io = TokioIo::new(stream);
    let service = service_fn(move |request: HyperRequest<Incoming>| {
        let tx = work_tx.clone();
        let peer = peer.to_string();
        async move {
            let response = handle_hyper_request(request, peer, tx, max_body).await;
            Ok::<_, Infallible>(response)
        }
    });
    let connection = http1::Builder::new().serve_connection(io, service);
    tokio::pin!(connection);
    if *shutdown_rx.borrow() {
        connection.as_mut().graceful_shutdown();
        let _ = connection.as_mut().await;
        return;
    }
    tokio::select! {
        result = connection.as_mut() => {
            let _ = result;
        }
        _ = shutdown_rx.changed() => {
            connection.as_mut().graceful_shutdown();
            let _ = connection.as_mut().await;
        }
    }
}

async fn accept_loop(
    listener: TcpListener,
    work_tx: Sender<WorkItem>,
    mut shutdown_rx: watch::Receiver<bool>,
    max_body: usize,
) {
    if *shutdown_rx.borrow() {
        return;
    }
    loop {
        tokio::select! {
            _ = shutdown_rx.changed() => {
                break;
            }
            accepted = listener.accept() => {
                match accepted {
                    Ok((stream, peer)) => {
                        let _ = stream.set_nodelay(true);
                        let connection_tx = work_tx.clone();
                        let connection_shutdown = shutdown_rx.clone();
                        tokio::spawn(async move {
                            serve_connection(stream, peer, connection_tx, connection_shutdown, max_body).await;
                        });
                    }
                    Err(err) => {
                        if !matches!(
                            err.kind(),
                            std::io::ErrorKind::ConnectionAborted | std::io::ErrorKind::ConnectionReset
                        ) {
                            tokio::time::sleep(Duration::from_millis(20)).await;
                        }
                    }
                }
            }
        }
    }
}

fn serve(
    ctx: &mut Context,
    app: &App,
    address: &str,
    options: ServerOptions,
) -> Result<Value, Error> {
    let snapshot = app.snapshot();

    let mut runtime_builder = tokio::runtime::Builder::new_multi_thread();
    runtime_builder.enable_all().thread_name("levitate-http");
    if let Some(workers) = options.workers {
        runtime_builder.worker_threads(workers);
    }
    let runtime = runtime_builder
        .build()
        .map_err(|err| Error::new("host", format!("failed to start HTTP runtime: {}", err)))?;

    let listener = runtime
        .block_on(async { TcpListener::bind(address).await })
        .map_err(|err| Error::new("io", format!("failed to bind '{}': {}", address, err)))?;
    let local_addr = listener
        .local_addr()
        .map(|addr| addr.to_string())
        .unwrap_or_else(|_| address.to_string());

    if let Some(on_ready) = &options.on_ready {
        if let Err(err) = ctx.invoke(on_ready, &[Value::str(&local_addr)]) {
            runtime.shutdown_timeout(Duration::from_millis(100));
            return Err(err);
        }
    }

    let (work_tx, work_rx) = mpsc::channel::<WorkItem>();
    let (shutdown_tx, shutdown_rx) = watch::channel(false);

    let accept_tx = work_tx.clone();
    let max_body = options.max_body_bytes;
    runtime.spawn(async move {
        accept_loop(listener, accept_tx, shutdown_rx, max_body).await;
    });
    drop(work_tx);

    let ctrl_shutdown = shutdown_tx.clone();
    runtime.spawn(async move {
        if tokio::signal::ctrl_c().await.is_ok() {
            let _ = ctrl_shutdown.send(true);
        }
    });

    let mut served: u64 = 0;
    let mut shutting_down = false;
    let mut result: Result<(), Error> = Ok(());

    loop {
        match work_rx.recv_timeout(Duration::from_millis(100)) {
            Ok(work) => {
                if shutting_down {
                    let _ = work
                        .reply
                        .send(error_response(503, "server is shutting down"));
                    continue;
                }
                if let Err(err) = ctx.check_cancelled() {
                    let _ = shutdown_tx.send(true);
                    let _ = work
                        .reply
                        .send(error_response(503, "server is shutting down"));
                    result = Err(err);
                    break;
                }
                let response = dispatch_request(ctx, &snapshot, work.request);
                served += 1;
                let _ = work.reply.send(response);
                if options.max_requests.is_some_and(|limit| served >= limit) {
                    shutting_down = true;
                    let _ = shutdown_tx.send(true);
                }
            }
            Err(RecvTimeoutError::Timeout) => {
                if let Err(err) = ctx.check_cancelled() {
                    let _ = shutdown_tx.send(true);
                    result = Err(err);
                    break;
                }
            }
            Err(RecvTimeoutError::Disconnected) => {
                break;
            }
        }
    }

    runtime.shutdown_timeout(Duration::from_millis(750));
    result?;

    ctx.map(vec![
        (Value::str("address"), Value::str(&local_addr)),
        (Value::str("requests"), Value::int(served as i64)),
    ])
}
