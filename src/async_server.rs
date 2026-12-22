//! Script-driven async server surface.
//!
//! The blocking `serve` call invokes handlers synchronously on the isolate
//! thread. The asynchronous surface splits serving into three awaitable steps
//! that the script drives itself:
//!
//! ```levitas
//! server = levitate.bind(app, "127.0.0.1:3000")
//! while true {
//!     req = await server.next()
//!     if req == none { break }
//!     res = await app.handle(req)
//!     await server.reply(req.id, res)
//! }
//! ```
//!
//! `server.next()` and `server.reply()` are async host operations/methods;
//! `app.handle(req)` returns a lazy task created with `task_scope`, so the
//! Levitas VM itself awaits sync or async route handlers (and propagates
//! cancellation into them). Middleware hooks (`before`/`after`) remain
//! synchronous because the pipeline inspects their result immediately.

use crate::app::{App, RouterSnapshot};
use crate::request::{DispatchTarget, Request, RequestData};
use crate::response::{ResponseData, value_to_response};
use crate::router::{Outcome, resolve};
use crate::server::{self, ServerOptions};
use bytes::Bytes;
use http_body_util::Full;
use hyper::Request as HyperRequest;
use hyper::Response as HyperResponse;
use hyper::body::Incoming;
use hyper::server::conn::http1;
use hyper::service::service_fn;
use hyper_util::rt::TokioIo;
use levitas_plugin::abi::LV_TAG_NONE;
use levitas_plugin::{
    AsyncNativeResult, AsyncNativeStart, Callback, Context, Error, HostOp, HostOpContext, HostType,
    NativeResult, Poll, Value, Waker, arity,
};
use std::cell::RefCell;
use std::collections::{HashMap, VecDeque};
use std::convert::Infallible;
use std::net::SocketAddr;
use std::rc::Rc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::{oneshot, watch};

struct QueuedRequest {
    request: RequestData,
    reply: oneshot::Sender<ResponseData>,
}

struct QueueState {
    incoming: VecDeque<QueuedRequest>,
    waiters: VecDeque<Waker>,
    closed: bool,
}

struct Shared {
    queue: Mutex<QueueState>,
    shutdown_tx: watch::Sender<bool>,
    address: String,
    requests: AtomicU64,
    max_requests: Option<u64>,
    max_body_bytes: usize,
}

enum PopResult {
    Item(QueuedRequest),
    Closed,
    Empty,
}

fn lock_queue(queue: &Mutex<QueueState>) -> MutexGuard<'_, QueueState> {
    queue
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

impl Shared {
    /// Wait for a request, or register `waker` to be woken when one arrives.
    /// The check and waiter registration happen under one lock so an enqueue
    /// cannot slip between them and miss the wakeup.
    fn try_pop_or_wait(&self, waker: Waker) -> PopResult {
        let mut queue = lock_queue(&self.queue);
        if let Some(item) = queue.incoming.pop_front() {
            return PopResult::Item(item);
        }
        if queue.closed {
            return PopResult::Closed;
        }
        if !queue.waiters.iter().any(|existing| existing.same(&waker)) {
            queue.waiters.push_back(waker);
        }
        PopResult::Empty
    }

    fn remove_waiter(&self, waker: &Waker) {
        let mut queue = lock_queue(&self.queue);
        if let Some(index) = queue
            .waiters
            .iter()
            .position(|existing| existing.same(waker))
        {
            queue.waiters.remove(index);
        }
    }

    fn enqueue(&self, item: QueuedRequest) -> bool {
        let wake = {
            let mut queue = lock_queue(&self.queue);
            if queue.closed {
                return false;
            }
            queue.incoming.push_back(item);
            queue.waiters.pop_front()
        };
        if let Some(waker) = wake {
            waker.wake();
        }
        true
    }

    fn close(&self) {
        let waiters = {
            let mut queue = lock_queue(&self.queue);
            if queue.closed {
                return;
            }
            queue.closed = true;
            queue.incoming.clear();
            std::mem::take(&mut queue.waiters)
        };
        let _ = self.shutdown_tx.send(true);
        for waker in waiters {
            waker.wake();
        }
    }
}

struct PendingRequest {
    reply: oneshot::Sender<ResponseData>,
    req_value: Value,
    matched_index: Option<usize>,
    pre_response: Option<ResponseData>,
}

struct ScriptState {
    next_id: i64,
    pending: HashMap<i64, PendingRequest>,
}

impl ScriptState {
    fn new() -> Self {
        ScriptState {
            next_id: 1,
            pending: HashMap::new(),
        }
    }
}

struct ServerInner {
    shared: Arc<Shared>,
    snapshot: RouterSnapshot,
    script: RefCell<ScriptState>,
    runtime: RefCell<Option<tokio::runtime::Runtime>>,
}

impl Drop for ServerInner {
    fn drop(&mut self) {
        self.shared.close();
        if let Some(runtime) = self.runtime.borrow_mut().take() {
            runtime.shutdown_timeout(Duration::from_millis(100));
        }
    }
}

/// Host value returned by `levitate.bind` / `app.bind`.
pub struct Server {
    inner: Rc<ServerInner>,
}

fn run_before_hooks(
    ctx: &mut Context,
    hooks: &[Callback],
    req_value: &Value,
) -> Option<ResponseData> {
    for hook in hooks {
        match ctx.invoke(hook, std::slice::from_ref(req_value)) {
            Ok(value) => {
                if value.tag() == LV_TAG_NONE {
                    continue;
                }
                if value.type_name() == "task" {
                    let err = Error::type_error(
                        "async middleware hooks are not supported by bind(); use a sync before hook",
                    );
                    return Some(server::error_response(500, &server::status_message(&err)));
                }
                return Some(match value_to_response(ctx, &value) {
                    Ok(response) => response,
                    Err(err) => server::error_response(500, &server::status_message(&err)),
                });
            }
            Err(err) => {
                return Some(server::error_response(500, &server::status_message(&err)));
            }
        }
    }
    None
}

/// Async host operation behind `await server.next()`.
struct NextOp {
    inner: Rc<ServerInner>,
    waiter: Option<Waker>,
}

impl NextOp {
    fn new(inner: Rc<ServerInner>) -> Self {
        NextOp {
            inner,
            waiter: None,
        }
    }

    fn clear_waiter(&mut self) {
        if let Some(waker) = self.waiter.take() {
            self.inner.shared.remove_waiter(&waker);
        }
    }

    fn prepare(
        &mut self,
        ctx: &mut HostOpContext,
        incoming: QueuedRequest,
    ) -> NativeResult {
        let id = {
            let mut script = self.inner.script.borrow_mut();
            let id = script.next_id;
            script.next_id += 1;
            id
        };

        let snapshot = &self.inner.snapshot;
        let resolution = resolve(
            &snapshot.routes,
            &incoming.request.method,
            &incoming.request.segments,
        );
        let (outcome, params, allowed) = match resolution {
            Some(resolution) => (
                Some(resolution.outcome),
                resolution.params,
                resolution.allowed,
            ),
            None => (None, Vec::new(), Vec::new()),
        };
        let mut request_data = incoming.request;
        request_data.params = params;

        let mut matched_index: Option<usize> = None;
        let initial_target = match outcome {
            Some(Outcome::Found { index, .. }) => {
                DispatchTarget::Handler(snapshot.routes[index].handler_value.clone())
            }
            Some(Outcome::AutoOptions) | Some(Outcome::MethodNotAllowed) => {
                DispatchTarget::Precomputed
            }
            None => match &snapshot.fallback_value {
                Some(value) => DispatchTarget::Fallback(value.clone()),
                None => DispatchTarget::Precomputed,
            },
        };

        let request = Request::with_dispatch(request_data, id, initial_target);
        let request_slot = request.clone();
        let req_value = match ctx.wrap_host(request) {
            Ok(value) => value,
            Err(err) => {
                let _ = incoming
                    .reply
                    .send(server::error_response(500, &server::status_message(&err)));
                return Err(err);
            }
        };

        // App-level before hooks run for every request, in registration order.
        let mut pre_response = run_before_hooks(ctx, &snapshot.before, &req_value);
        if pre_response.is_none() {
            match outcome {
                Some(Outcome::Found { index, .. }) => {
                    matched_index = Some(index);
                    pre_response =
                        run_before_hooks(ctx, &snapshot.routes[index].inner_before, &req_value);
                }
                Some(Outcome::AutoOptions) => {
                    pre_response = Some(server::auto_options_response(&allowed));
                }
                Some(Outcome::MethodNotAllowed) => {
                    pre_response = Some(server::method_not_allowed_response(&allowed));
                }
                None => {
                    if snapshot.fallback_value.is_none() {
                        pre_response = Some(ResponseData::text(404, "not found".to_string()));
                    }
                }
            }
        }

        if pre_response.is_some() {
            // Short-circuited or synthetic response: `app.handle(req)` will
            // resolve to none immediately and `reply` uses `pre_response`.
            request_slot.precompute();
        }

        {
            let mut script = self.inner.script.borrow_mut();
            script.pending.insert(
                id,
                PendingRequest {
                    reply: incoming.reply,
                    req_value: req_value.clone(),
                    matched_index,
                    pre_response,
                },
            );
        }
        Ok(req_value)
    }
}

impl HostOp for NextOp {
    fn poll(&mut self, context: &mut HostOpContext) -> Poll<NativeResult> {
        let waker = context.waker();
        match self.inner.shared.try_pop_or_wait(waker.clone()) {
            PopResult::Item(incoming) => {
                self.clear_waiter();
                Poll::Ready(self.prepare(context, incoming))
            }
            PopResult::Closed => {
                self.clear_waiter();
                Poll::Ready(Ok(Value::none()))
            }
            PopResult::Empty => {
                self.waiter = Some(waker);
                Poll::Pending
            }
        }
    }

    fn cancel(&mut self) {
        self.clear_waiter();
    }
}

impl Drop for NextOp {
    fn drop(&mut self) {
        self.clear_waiter();
    }
}

fn server_next(
    _ctx: &mut Context,
    server: &Server,
    _args: &[Value],
) -> AsyncNativeResult {
    Ok(AsyncNativeStart::Pending(Box::new(NextOp::new(
        server.inner.clone(),
    ))))
}

fn server_reply(
    ctx: &mut Context,
    server: &Server,
    args: &[Value],
) -> AsyncNativeResult {
    let id = match args[0].as_int() {
        Ok(id) => id,
        Err(int_error) => match ctx.host_ref::<Request>(&args[0]) {
            Ok(request) => request.id(),
            Err(_) => return Err(int_error),
        },
    };
    let pending = {
        let mut script = server.inner.script.borrow_mut();
        script.pending.remove(&id)
    };
    let Some(pending) = pending else {
        return Err(Error::value(format!("unknown request id '{}'", id)));
    };

    let mut response = match pending.pre_response {
        Some(response) => response,
        None => match value_to_response(ctx, &args[1]) {
            Ok(response) => response,
            Err(err) => server::error_response(500, &server::status_message(&err)),
        },
    };

    let snapshot = &server.inner.snapshot;

    // Scoped inner after hooks (inner-to-outer, already stored in execution order).
    if let Some(index) = pending.matched_index {
        for hook in &snapshot.routes[index].inner_after {
            match server::apply_after(ctx, hook, &pending.req_value, response) {
                Ok(next) => response = next,
                Err(err) => {
                    response = server::error_response(500, &server::status_message(&err));
                    break;
                }
            }
        }
    }

    // App-level after hooks run in reverse registration order (onion order).
    for hook in snapshot.after.iter().rev() {
        match server::apply_after(ctx, hook, &pending.req_value, response) {
            Ok(next) => response = next,
            Err(err) => {
                response = server::error_response(500, &server::status_message(&err));
                break;
            }
        }
    }

    let _ = pending.reply.send(response);
    let served = server.inner.shared.requests.fetch_add(1, Ordering::SeqCst) + 1;
    if server
        .inner
        .shared
        .max_requests
        .is_some_and(|limit| served >= limit)
    {
        server.inner.shared.close();
    }

    Ok(AsyncNativeStart::ready(Value::none()))
}

fn server_property_address(ctx: &mut Context, server: &Server) -> NativeResult {
    let _ = ctx;
    Ok(Value::str(&server.inner.shared.address))
}

fn server_property_requests(ctx: &mut Context, server: &Server) -> NativeResult {
    let _ = ctx;
    Ok(Value::int(
        server.inner.shared.requests.load(Ordering::SeqCst) as i64,
    ))
}

fn server_stats(ctx: &mut Context, server: &Server, _args: &[Value]) -> NativeResult {
    let requests = server.inner.shared.requests.load(Ordering::SeqCst) as i64;
    let address = server.inner.shared.address.clone();
    ctx.map(vec![
        (Value::str("address"), Value::str(&address)),
        (Value::str("requests"), Value::int(requests)),
    ])
}

fn server_close(ctx: &mut Context, server: &Server, _args: &[Value]) -> NativeResult {
    let _ = ctx;
    server.inner.shared.close();
    Ok(Value::none())
}

fn server_display(server: &Server) -> String {
    format!("server({})", server.inner.shared.address)
}

pub fn server_type() -> HostType<Server> {
    HostType::new("server")
        .display(server_display)
        .async_method("next", arity::exact(0), server_next)
        .async_method("reply", arity::exact(2), server_reply)
        .read_only_method("stats", arity::exact(0), server_stats)
        .mutating_method("close", arity::exact(0), server_close)
        .property("address", server_property_address)
        .property("requests", server_property_requests)
}

async fn handle_hyper_request(
    request: HyperRequest<Incoming>,
    peer: String,
    shared: Arc<Shared>,
    max_body: usize,
) -> HyperResponse<Full<Bytes>> {
    let (request_data, method) = match server::read_http_request(request, peer, max_body).await {
        Ok(parsed) => parsed,
        Err(response) => return response,
    };
    let (reply_tx, reply_rx) = oneshot::channel();
    if !shared.enqueue(QueuedRequest {
        request: request_data,
        reply: reply_tx,
    }) {
        return server::response_to_hyper(
            server::error_response(503, "server is shutting down"),
            &method,
        );
    }
    match reply_rx.await {
        Ok(response) => server::response_to_hyper(response, &method),
        Err(_) => server::response_to_hyper(
            server::error_response(503, "server is shutting down"),
            &method,
        ),
    }
}

async fn serve_connection(
    stream: TcpStream,
    peer: SocketAddr,
    shared: Arc<Shared>,
    mut shutdown_rx: watch::Receiver<bool>,
    max_body: usize,
) {
    let io = TokioIo::new(stream);
    let service = service_fn(move |request: HyperRequest<Incoming>| {
        let shared = shared.clone();
        let peer = peer.to_string();
        async move {
            let response = handle_hyper_request(request, peer, shared, max_body).await;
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
    shared: Arc<Shared>,
    mut shutdown_rx: watch::Receiver<bool>,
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
                        let connection_shared = shared.clone();
                        let connection_shutdown = shutdown_rx.clone();
                        let max_body = shared.max_body_bytes;
                        tokio::spawn(async move {
                            serve_connection(
                                stream,
                                peer,
                                connection_shared,
                                connection_shutdown,
                                max_body,
                            )
                            .await;
                        });
                    }
                    Err(err) => {
                        if !matches!(
                            err.kind(),
                            std::io::ErrorKind::ConnectionAborted
                                | std::io::ErrorKind::ConnectionReset
                        ) {
                            tokio::time::sleep(Duration::from_millis(20)).await;
                        }
                    }
                }
            }
        }
    }
}

/// Entry point shared by module `bind(app, address[, options])` and
/// `app.bind(address[, options])`.
pub fn bind_with_args(ctx: &mut Context, app: &App, args: &[Value]) -> NativeResult {
    let address = args[0].as_str()?.to_string();
    let options = if args.len() >= 2 {
        ServerOptions::parse(ctx, &args[1])?
    } else {
        ServerOptions::default()
    };
    bind(ctx, app, &address, options)
}

fn bind(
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

    let (shutdown_tx, shutdown_rx) = watch::channel(false);
    let shared = Arc::new(Shared {
        queue: Mutex::new(QueueState {
            incoming: VecDeque::new(),
            waiters: VecDeque::new(),
            closed: false,
        }),
        shutdown_tx,
        address: local_addr,
        requests: AtomicU64::new(0),
        max_requests: options.max_requests,
        max_body_bytes: options.max_body_bytes,
    });

    let accept_shared = shared.clone();
    let accept_shutdown = shutdown_rx.clone();
    runtime.spawn(async move {
        accept_loop(listener, accept_shared, accept_shutdown).await;
    });

    let ctrl_shared = shared.clone();
    runtime.spawn(async move {
        if tokio::signal::ctrl_c().await.is_ok() {
            ctrl_shared.close();
        }
    });

    let inner = Rc::new(ServerInner {
        shared,
        snapshot,
        script: RefCell::new(ScriptState::new()),
        runtime: RefCell::new(Some(runtime)),
    });
    ctx.wrap_host(Server { inner })
}
