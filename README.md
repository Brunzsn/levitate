# Levitate

**A hyper-powered HTTP server framework for the [Levitas](https://github.com/Brunzsn/levitas/) language.**

Levitate is not a standalone server binary. It is an **external native library**
built in Rust and delivered to Levitas through the versioned **Levitas plugin
ABI v1** (`lv_plugin_entry_v1`). Levitas scripts import it like any other
module:

```levitas
import levitate

app = levitate.app()

app.get("/", function(req) {
    return levitate.text("Hello from Levitate!")
})

app.get("/users/:id", function(req) {
    return levitate.json({"id": req.param("id")})
})

levitate.serve(app, "127.0.0.1:3000")
```

Under the hood Levitate uses **[hyper 1](https://hyper.rs/)** and **Tokio** for
HTTP/1.1 parsing, connection management, keep-alive, and body I/O. The public
API is inspired by [Axum](https://github.com/tokio-rs/axum): a router with
method + path routing, path parameters, nested routers, middleware hooks,
fallbacks, and typed request/response host values.

---

## How it works

```
 Levitas project root
 ├─ main.lv                  import levitate
 └─ src/
     └─ levitate.dll         (or liblevitate.so / liblevitate.dylib)
             │  exports lv_plugin_entry_v1  (Levitas plugin ABI v1)
             ▼
       levitate crate (Rust cdylib)
         ├─ levitas-plugin SDK  → module/exports/host types
         └─ hyper + Tokio       → HTTP transport on worker threads
```

- **Crate type:** `cdylib` (with `rlib` kept for `cargo test`).
- **Plugin ABI:** `export_module! { name = "levitate", ... }` generates the
  single C entry point `lv_plugin_entry_v1`, plus the typed export/host-type
  descriptor tables.
- **Module name:** `levitate` — a single identifier with no dots, exactly what
  the Levitas dynamic plugin loader requires.
- **Loader ABI path:** Levitas resolves `import levitate` to the first enabled
  plugin search directory containing the platform library name:

  | Platform | Loader looks for |
  |---|---|
  | Windows | `<project-root>/src/levitate.dll` |
  | Linux / BSD | `<project-root>/src/liblevitate.so` |
  | macOS | `<project-root>/src/liblevitate.dylib` |

  The official `lv` CLI enables dynamic plugins by default for `run`, `repl`,
  and `test` and searches only `<project-root>/src/`; `--no-plugins` disables
  loading. Embedders calling the Levitas embedder API enable plugins explicitly
  with `.plugin_search_dir("src")` (plugins are off by default for embedders).
- **Lazy loading:** Levitas only opens and validates the library when a script
  actually imports `levitate`.
- **Threading:** Tokio + hyper run the network side on worker threads. Script
  callbacks (middleware, handlers, fallbacks, `on_ready`) must execute on the
  Levitas isolate thread. Blocking `serve` hands requests over a channel to
  the isolate thread and runs the routing pipeline there; the script-driven
  async surface (`bind` + `server.next()` / `app.handle(req)` /
  `server.reply()`) pulls requests on the isolate thread and `await`s sync or
  async handlers in the Levitas VM.

---

## Requirements

- Rust toolchain with edition 2024 support (developed against Rust 1.100).
- A Levitas source checkout at `../Levitas` relative to this repository
  (Levitate depends on `../Levitas/crates/plugin`). Adjust the path dependency
  in `Cargo.toml` if your Levitas checkout lives elsewhere.
- The `lv` binary from Levitas (`cargo build` in the Levitas workspace, or
  `forge build` during Levitas development).

## Build & install the plugin

```powershell
# From the levitate repository
cargo build

# Copy the built plugin into your project's search directory
New-Item -ItemType Directory -Force ..\my-app\src | Out-Null
Copy-Item target\debug\levitate.dll ..\my-app\src\levitate.dll

# Run a Levitas script from the project
lv run ..\my-app\main.lv
```

```bash
# Linux / macOS equivalent
cargo build
mkdir -p ../my-app/src
cp target/debug/liblevitate.so ../my-app/src/     # liblevitate.dylib on macOS
lv run ../my-app/main.lv
```

For a release plugin use `cargo build --release` and copy from
`target/release/`. The plugin filename must be exactly `levitate` (with the
platform prefix/suffix shown above), because the loader derives the filename
from the imported module name.

### Try the bundled examples

```powershell
cargo build
New-Item -ItemType Directory -Force examples\hello\src, examples\api\src, examples\async\src | Out-Null
Copy-Item target\debug\levitate.dll examples\hello\src\
Copy-Item target\debug\levitate.dll examples\api\src\
Copy-Item target\debug\levitate.dll examples\async\src\
lv run examples\hello\main.lv
lv run examples\api\main.lv
lv run examples\async\main.lv
```

(`examples/*/src/` is gitignored so copied binaries stay out of version control.)

---

## API reference

Everything is exported from the `levitate` module.

### Module functions & constants

| Export | Signature | Description |
|---|---|---|
| `app()` | `() -> app` | Create a new router/application. |
| `serve` | `(app, address[, options]) -> map` | Bind and serve with hyper; blocks the script until shutdown, then returns stats `{"address": string, "requests": int}`. Handlers/middleware must be synchronous. |
| `bind` | `(app, address[, options]) -> server` | Bind and start the hyper runtime in the background, returning a `server` handle for the script-driven async loop. Options are the same as `serve`; `on_ready` runs during `bind`. |
| `text` | `(string) -> response` | 200 `text/plain; charset=utf-8`. |
| `html` | `(string) -> response` | 200 `text/html; charset=utf-8`. |
| `json` | `(value) -> response` | 200 `application/json; charset=utf-8` (serializes maps/lists/primitives). |
| `bytes` | `(bytes \| string) -> response` | 200 `application/octet-stream`. |
| `status` | `(int) -> response` | Empty response with that HTTP status. |
| `redirect` | `(location[, code = 302]) -> response` | Redirect response; `code` must be 300–399; sets `Location`. |
| `VERSION` | `string` constant | Levitate crate version (`"0.1.0"`). |

`address` is anything Tokio's `TcpListener::bind` accepts, e.g.
`"127.0.0.1:3000"`, `"0.0.0.0:8080"`, `"localhost:3000"`, or
`"127.0.0.1:0"` for an OS-assigned port (read it from `on_ready` or the
returned stats map).

### `serve` / `bind` options

The optional options argument is a map. Unknown keys are errors. The same
options apply to `levitate.serve(app, address, options)`, `app.serve(...)`,
`levitate.bind(app, address, options)`, and `app.bind(...)`.

| Key | Type | Default | Meaning |
|---|---|---|---|
| `max_requests` | positive int | unset | Gracefully stop after serving this many requests (returns stats). Useful for scripts and tests. |
| `workers` | int 1–1024 | Tokio default | Number of Tokio worker threads for hyper. |
| `max_body_bytes` | int >= 0 | `2097152` (2 MiB) | Maximum request body size; larger requests get `413 payload too large`. `0` means unlimited. Requests declaring an oversized `Content-Length` are rejected before reading the body. |
| `on_ready` | function(addr) | unset | Called once after a successful bind with the bound address string (e.g. `"127.0.0.1:54321"`). If it throws, `serve` fails before accepting requests. |

Shutdown happens when:

- the `max_requests` limit is reached (in-flight and keep-alive connections are
  asked to close gracefully),
- **Ctrl-C** is received (a Tokio signal task requests graceful shutdown),
- the hosting task is cancelled (checked periodically while waiting for
  requests), or
- a bind/runtime error occurs before serving.

On normal shutdown `serve` returns a map:
`{"address": string, "requests": int}`.

### Async server loop (`bind`)

`bind` returns a `server` host value and lets script code drive request
dispatch. This is the way to use `async function` handlers/fallbacks (and any
handler that internally `await`s), because `await` then runs in the Levitas VM
itself:

```levitas
import levitate
from std.time import sleep

app = levitate.app()
app.get("/slow", async function(req) {
    await sleep(50)
    return {"ok": true}
})

server = levitate.bind(app, "127.0.0.1:3000")
while true {
    req = await server.next()
    if req == none { break }
    try {
        res = await app.handle(req)
    } catch e {
        res = levitate.text("internal server error: " + string(e)).with_status(500)
    }
    await server.reply(req.id, res)
}
```

How the loop works:

- `await server.next()` waits for the next fully-read request, resolves the
  route (populating `req.params`), runs `before` hooks, and returns a `request`
  value (or `none` once the server has shut down/closed or reached
  `max_requests`).
- `await app.handle(req)` returns a task created with `task_scope`. The VM
  `await`s it, so both sync handlers and async handlers work, and async
  handlers are suspendable/cancellable through normal Levitas task semantics.
  A matched route's handler or the fallback runs; synthetic responses
  (`404`/`405`/auto-`OPTIONS`/`before` short-circuit) resolve to `none` and are
  supplied by `reply` instead.
- `await server.reply(req.id, res)` converts the handler's return value using
  the same rules as `serve`, runs scoped and app-level `after` hooks, and sends
  the response back to hyper. `server.reply(req, res)` also accepts the request
  value directly.
- Handler errors propagate through `await app.handle(req)` as catchable script
  errors; wrap the await in `try`/`catch` if the loop should keep running (as
  in the example above). `before`/`after` hooks are still synchronous in this
  loop because the pipeline must inspect/transform their result immediately.
- Request values produced by `server.next()` carry a positive integer `id`
  (`req.id`), used to match the reply to the in-flight HTTP exchange. Requests
  created by blocking `serve` have `id == 0`.

`server` host value:

| Member | Signature | Meaning |
|---|---|---|
| `next` | `async () -> request \| none` | Wait for the next request; `none` when closed, cancelled, or `max_requests` is reached. |
| `reply` | `async (id \| request, value) -> none` | Convert `value` to a response, run `after` hooks, and send it. |
| `address` | string property | Bound address (useful with `"127.0.0.1:0"`). |
| `requests` | int property | Number of replies sent so far. |
| `stats` | `() -> map` | `{"address": string, "requests": int}`. |
| `close` | `() -> none` | Stop accepting new requests and make pending/future `next()` calls resolve to `none`. |

### `app` — router

Methods mutate the shared router state and return the same `app` handle, so
registration can be chained or written as statements.

| Method | Signature | Description |
|---|---|---|
| `get` / `post` / `put` / `patch` / `delete` / `head` / `options` | `(pattern, handler) -> app` | Register a handler for that method and pattern. Re-registering the same method + pattern replaces the earlier route. |
| `route` | `(method, pattern, handler) -> app` | Register any method token (normalized to uppercase). |
| `before` | `(fn(req)) -> app` | Add an app-level pre-routing middleware hook (runs for every request, including 404/405, in registration order). Return `none` to continue, or any handler-return value to short-circuit the response. |
| `after` | `(fn(req, res)) -> app` | Add an app-level response hook. Receives `(request, response)`; return the new response (e.g. `return res.with_header(...)`). Returning `none` keeps the current response. Runs in reverse registration order (onion order) for every response, including short-circuits, 404/405/OPTIONS, and 500 errors. |
| `fallback` | `(fn(req)) -> app` | Handler for paths that match no route. Without one, unmatched paths get `404 text/plain "not found"`. |
| `nest` | `(prefix, other_app) -> app` | Snapshot another app's routes and scoped middleware at call time and mount them under a static prefix (e.g. `/api`). Nested `before`/`after` hooks apply only to the nested routes, wrapping inside the parent app's hooks. A nested app's fallback is not copied; the parent fallback remains in charge. |
| `merge` | `(other_app) -> app` | Like `nest`, mounted at `/`. |
| `routes` | `() -> list` | Introspection: list of `{"method": string, "path": string}` (canonical patterns) in registration order. |
| `handle` | `(req) -> task` | Awaitable dispatch for a request from `server.next()`; run `res = await app.handle(req)` in the async server loop. |
| `serve` | `(address[, options]) -> map` | Convenience wrapper for `levitate.serve(app, address[, options])`. |
| `bind` | `(address[, options]) -> server` | Convenience wrapper for `levitate.bind(app, address[, options])`. |

Handlers are called with **one argument**: a `request` host value. Use
closures to capture configuration; because closure captures are read-only
snapshots, use `std.cell` or another host value for shared mutable state
across requests (for example a request counter).

### Routing patterns

- Static: `/users`, `/health`.
- Parameter: `/users/:id` or Axum-style `/users/{id}` — captures one path
  segment. Parameter names must be valid identifiers (letter/`_` first, then
  letters/digits/`_`), and duplicates in one pattern are rejected.
- Trailing wildcard: `/files/*path` or `/files/{*path}` — must be the last
  segment and captures the remaining path segments joined with `/` (it may
  capture the empty string, e.g. `/files`).
- Patterns must start with `/` and cannot contain `?` or `#`. Empty segments
  are collapsed, so `/users/` canonicalizes to `/users`; incoming paths are
  normalized the same way (trailing and duplicate slashes ignored).
- Request path segments are percent-decoded (UTF-8 lossily) before matching;
  parameter values and `req.path` are decoded. `req.raw_path` keeps the raw URI
  path.
- **Precedence:** static > parameter > wildcard, compared left to right; an
  exact endpoint beats a trailing wildcard that matches an empty remainder.
  Remaining ties go to the earliest-registered pattern.
- **Method resolution:** the best-matching path pattern is chosen first, then
  the method. If the path matches but the method does not, the response is
  `405 method not allowed` with an `Allow` header (and `text/plain` body).
  `HEAD` automatically falls back to a `GET` route (explicit `HEAD` wins);
  the body is omitted but `Content-Length` reflects the GET body.
  `OPTIONS` is answered automatically with `204` + `Allow` when no explicit
  `OPTIONS` route exists. `Allow` lists registered methods plus implicit
  `HEAD` (when `GET` exists) and `OPTIONS`.

### Request host value

Handlers, `before` hooks, `after` hooks, and fallbacks receive a `request`
value. Route parameters are already resolved when middleware runs, so hooks can
inspect them too.

**Properties**

| Property | Type | Meaning |
|---|---|---|
| `method` | string | Uppercase request method. |
| `path` | string | Normalized, percent-decoded path (no query string). |
| `raw_path` | string | Raw URI path as sent by the client. |
| `query_string` | string | Raw query without `?` (`""` if none). |
| `query` | map | Query parameters decoded via `application/x-www-form-urlencoded` rules. First occurrence wins for duplicate keys. |
| `headers` | map | Lowercase header names to string values. First occurrence wins for repeated headers. |
| `params` | map | Captured path parameters. |
| `body` | bytes | Raw request body. |
| `remote_addr` | string | Peer socket address (e.g. `"127.0.0.1:5001"`). |
| `id` | int | In-flight request id for `server.reply(req.id, res)`; `0` in blocking `serve`. |

**Methods**

| Method | Signature | Meaning |
|---|---|---|
| `param` | `(name) -> string \| none` | Path parameter lookup. |
| `query_param` | `(name) -> string \| none` | First query value for `name`. |
| `query_all` | `(name) -> list` | All query values for `name`, in order (possibly `[]`). |
| `header` | `(name) -> string \| none` | Case-insensitive header lookup. |
| `text` | `() -> string` | UTF-8 body; invalid UTF-8 raises a catchable `value` error. |
| `json` | `() -> value` | Parse body as JSON into Levitas values. Invalid JSON raises a catchable `parse` error. JSON objects become maps (order preserved); `null` becomes `none`; arrays become lists; integers that fit become ints, other numbers floats. |
| `form` | `() -> map` | Parse body as `application/x-www-form-urlencoded` into a map (first occurrence wins). |
| `bytes` | `() -> bytes` | Raw body (same as the `body` property). |

### Response host value

`response` values are immutable builders: every `with_*` method returns a new
`response` with the change applied. Responses compare by value (status,
headers, body).

**Properties**

| Property | Type | Meaning |
|---|---|---|
| `status` | int | HTTP status code. |
| `headers` | map | Lowercase header names to values. |
| `body` | bytes | Response body bytes. |
| `text` | string | Body decoded as UTF-8 lossily (for inspection/debugging). |
| `content_type` | string \| none | Value of the `Content-Type` header, if present. |

**Methods**

| Method | Signature | Meaning |
|---|---|---|
| `with_status` | `(int) -> response` | Replace status code (100–999 validated). |
| `with_header` | `(name, value) -> response` | Set/replace a header (name and value validated). |
| `with_content_type` | `(string) -> response` | Set/replace `Content-Type`. |
| `with_body` | `(string) -> response` | Replace body with UTF-8 text, leaving headers unchanged. |
| `with_text` | `(string) -> response` | Replace body and set `text/plain; charset=utf-8`. |
| `with_html` | `(string) -> response` | Replace body and set `text/html; charset=utf-8`. |
| `with_json` | `(value) -> response` | Replace body with serialized JSON and set `application/json; charset=utf-8`. |
| `with_bytes` | `(bytes \| string) -> response` | Replace body and set `application/octet-stream`. |

### Handler return values

A handler, fallback, `before` short-circuit, or `after` replacement may return:

| Returned value | Resulting HTTP response |
|---|---|
| `response` host value | Used as built. |
| `string` | `200`, `text/plain; charset=utf-8`. |
| `bytes` | `200`, `application/octet-stream`. |
| `map`, `list`, `int`, `float`, `bool` | `200`, JSON body, `application/json; charset=utf-8`. |
| `none` | In a handler/fallback: `200` empty body. In an `after` hook: keep the current response. |
| Anything else (function, module, error, host value other than `response`, task, ...) | Becomes a `500` response via the error path (in `bind`, the awaited `app.handle(req)` task resolves to the handler's returned value first). |

JSON details: map keys must be strings; non-finite floats (`NaN`, infinity),
bytes, errors, functions, modules, and host values cannot be serialized as
JSON. Serialization is compact and preserves map insertion order.

### Errors

- In blocking `serve`, thrown script errors inside handlers/hooks/fallbacks do
  **not** crash the server: they become `500 text/plain` responses with body
  `internal server error: <kind>: <message>` (for example
  `internal server error: user: boom` or
  `internal server error: parse: invalid JSON: ...`).
- In the `bind` loop, handler errors surface at `await app.handle(req)` as
  catchable Levitas errors (same kind/message); wrap the await in `try`/`catch`
  to convert them to a response and keep the loop running. Errors from
  `after` hooks and return-value conversion during `server.reply` still become
  `500` responses automatically.
- If an `after` hook throws, that hook's error becomes the `500` response and
  remaining `after` hooks are skipped.
- Invalid route patterns, non-function handlers, invalid option values, invalid
  status codes/headers, and JSON parse/serialize failures are ordinary
  catchable Levitas errors with kinds `type`, `value`, `parse`, etc.
- Bind failures raise kind `io` (for example
  `failed to bind '127.0.0.1:3000': ...`). Runtime startup failures raise kind
  `host`.

### Request pipeline

For each request, on the Levitas isolate thread:

1. Resolve the best matching route pattern and method (populating `req.params`).
2. Run app-level `before` hooks in registration order; a non-`none` return
   short-circuits to that response.
3. If a route matched: run its nested-scope `before` hooks (inner scopes first),
   then call the handler; if no route matched: call the fallback (or default
   404/405/OPTIONS response).
4. Run the matched route's nested-scope `after` hooks in execution order
   (innermost first).
5. Run app-level `after` hooks in reverse registration order.
6. Send the response back to hyper (HEAD and 1xx/204/304 bodies are stripped
   per HTTP rules).

In blocking `serve`, middleware and handlers must be **synchronous** functions:
async functions return a lazy `task` value that `serve`'s direct native call
cannot await. Use the `bind` / `server.next()` / `app.handle(req)` /
`server.reply()` loop for `async function` handlers (see **Async server loop**
above). `before`/`after` middleware hooks remain synchronous in both modes.

---

## Execution model & limitations

- **Hyper/Tokio concurrency, sequential script callbacks.** Connections and
  request bodies are handled concurrently by Tokio workers; script callbacks are
  invoked one at a time on the isolate thread (single-threaded Levitas
  executor). A slow handler delays later requests on that server. With `bind`,
  the script loop itself is sequential unless it spawns tasks (for example
  `std.task.spawn`) around `app.handle(req)`; in-flight requests queue on the
  Tokio side. Keep handlers quick; move heavy CPU/blocking work out of process
  or across isolates in Levitas if needed.
- **Blocking `serve` vs script-driven `bind`.** `serve` is a synchronous native
  call that blocks the current isolate until shutdown and only invokes sync
  handlers. `bind` returns immediately and requires the script loop to await
  `server.next()`, `app.handle(req)`, and `server.reply(...)`, enabling async
  handlers. In both modes register routes/middleware before starting the server:
  each snapshots the router at startup, and later mutations do not affect the
  running server.
- **No TLS / HTTP2 yet.** Hyper is configured with HTTP/1.1 only
  (`http1::Builder`); put Levitate behind a TLS reverse proxy such as Caddy,
  nginx, or Traefik for HTTPS. HTTP/2 could be enabled later with
  `hyper-util`'s auto connection builder.
- **Request bodies are buffered** (up to `max_body_bytes`) before handlers
  run; streaming bodies are not exposed yet.
- **No connection/read timeouts or rate limiting** are configured; handle those
  at the reverse-proxy layer or add them to the router hooks.
- **Header/query duplicates:** maps keep the first occurrence; use
  `query_all` for repeated query parameters. Response headers are single-value
  (set/replace).
- **No dynamic route removal.** Routes can be replaced by re-registering the
  same method + canonical pattern; `routes()` shows the current table.

---

## Benchmarks

`benchmarks/` contains a reproducible localhost benchmark harness comparing
Levitate (release plugin + release `lv`), `Bun.serve` TypeScript, and
`FastAPI` (single-worker uvicorn). Clean run on the development machine
(Intel i3-1005G1, 2 cores / 4 logical CPUs, Windows 11, Bun 1.4.5, FastAPI
0.168.3, uvicorn 0.58.0; warmup 2 s / measured 5 s; 0 errors in all 24 cells):

| Route | Connections | Bun req/s | Levitate req/s | FastAPI 1w req/s | Levitate vs Bun | Levitate vs FastAPI |
|---|---:|---:|---:|---:|---:|---:|
| `/` | 1 | 19,544 | 9,545 | 4,356 | 48.8% | 2.19× |
| `/` | 8 | 29,354 | 23,169 | 4,512 | 78.9% | 5.13× |
| `/` | 32 | 27,521 | 20,884 | 4,694 | 75.9% | 4.45× |
| `/` | 64 | 26,583 | 20,358 | 4,555 | 76.6% | 4.47× |
| `/json` | 8 | 28,540 | 22,007 | 4,016 | 77.1% | 5.48× |
| `/json` | 32 | 27,612 | 20,309 | 4,093 | 73.6% | 4.96× |

Peak throughput was **Bun ~29.4k req/s**, **Levitate ~23.2k req/s**, and
**FastAPI (1 worker) ~4.7k req/s**. See
[`benchmarks/README.md`](benchmarks/README.md) for full tables including
latency percentiles, the FastAPI multi-worker note, methodology, caveats, and
how to run it yourself.

## Roadmap

[`ROADMAP.md`](ROADMAP.md) lists the remaining shortcomings before Levitate
is a full framework comparable to Axum, Hono, Elysia, Express, or FastAPI. The
list was audited against those five frameworks; items fewer than three of them
provide were removed. It includes planned first-party frontend routing for
serving Vite `dist` exports (SPA history fallback, static cache policy, safe
path handling) — Axum has no built-in equivalent (it relies on Tower-HTTP
`ServeDir`).

## Repository layout

```
levitate/
├─ Cargo.toml          cdylib + rlib, hyper/tokio/levitas-plugin deps
├─ src/
│  ├─ lib.rs           plugin exports (export_module!), host type registration
│  ├─ app.rs           app router host type, middleware, nesting, route table
│  ├─ router.rs        pure path pattern parsing/matching/resolution + tests
│  ├─ request.rs       request host type
│  ├─ response.rs      response host type + handler return conversion
│  ├─ json.rs          Levitas ↔ JSON conversion
│  ├─ server.rs        hyper/Tokio blocking serve bridge and request pipeline
│  └─ async_server.rs  bind()/next()/reply() script-driven async server loop
└─ examples/
   ├─ hello/           minimal Levitate server
   ├─ api/             routing, JSON, form, middleware, nesting, fallback demo
   └─ async/           async handlers driven by the bind server loop
 benchmarks/           Levitate vs Bun.serve benchmark harness and results
 ROADMAP.md            shortcomings and parity checklist to full framework status
```

## Development

```powershell
cargo test          # pure router / request / response unit tests
cargo check --all-targets
cargo build         # produces target/debug/levitate.dll
```

End-to-end testing requires a Levitas `lv` binary: copy the built plugin into
a project's `src/` directory, run the script, and send HTTP requests to the
printed address (see the examples).
