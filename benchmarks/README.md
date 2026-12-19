# Levitate benchmarks

Reproducible localhost comparison of **Levitate (release plugin + release
Levitas `lv`)** against **Bun.serve (TypeScript)** and **FastAPI
(single-worker uvicorn on Python 3.13 / Windows)**, using the included
std-only Rust HTTP/1.1 keep-alive load generator.

## Files

| File | Purpose |
|---|---|
| `loadgen.rs` | Std-only Rust load generator (compiled by the orchestrator with `rustc -O`). Keep-alive HTTP/1.1, fixed number of concurrent connections, warmup + fixed measurement window, reports req/s, error counts, and latency percentiles. |
| `run-bench.mjs` | Bun orchestrator: compiles the loadgen, copies the release plugin into the bench project's `src/`, starts each server, sanity-checks responses, runs every route × concurrency combination, kills process trees cleanly, prints/saves results. |
| `bun-server.ts` | Reference Bun/TypeScript server. |
| `levitate-server/main.lv` | Reference Levitate server (same routes/responses as the others). |
| `fastapi_server.py` | Reference FastAPI server (`async def` handlers, `PlainTextResponse` / dict JSON). |
| `results.json` | Raw results from the clean recorded run below. |

## How to run

```powershell
# 1. Release build of the Levitate plugin
cargo build --release

# 2. Optional FastAPI environment (example uses uv; plain pip works too)
uv venv ..\fastapi-bench-venv --python "C:\Path\To\Python313\python.exe"
uv pip install --python ..\fastapi-bench-venv\Scripts\python.exe fastapi "uvicorn[standard]"

# 3. Run the clean comparison (Bun + Levitate + FastAPI single worker)
bun benchmarks/run-bench.mjs --servers "bun,levitate,fastapi-1w" ^
  --fastapi-python "..\fastapi-bench-venv\Scripts\python.exe" ^
  --output benchmarks/results.json
```

Options:

```text
--duration 5                  measured seconds per run
--warmup 2                    warmup seconds per run
--connections 1,8,32,64       concurrent keep-alive connections
--routes /,/json              request paths
--servers bun,levitate        (default) or fastapi / fastapi-Nw
--fastapi-python python       Python with fastapi + uvicorn installed
                              (also FASTAPI_PYTHON env var)
--output benchmarks/results.json
```

Server specs:

- `bun` — `benchmarks/bun-server.ts` on `127.0.0.1:39002`
- `levitate` — `lv run main.lv` from `benchmarks/levitate-server` on
  `127.0.0.1:39001`
- `fastapi` / `fastapi-1w` — `python -m uvicorn fastapi_server:app` on
  `127.0.0.1:39003`
- `fastapi-2w`, `fastapi-4w` — uvicorn `--workers N` on ports `39004` /
  `39006` (see the multi-worker note below)

The orchestrator waits for both `/` and `/json` to return the expected
responses before timing, gives multi-worker uvicorn a 4 s settle window, and
stops servers by killing the whole process tree (`taskkill /T /F` on Windows)
so worker children cannot leak or hold inherited stdio handles.

## Test methodology

- **Routes (identical semantics):**
  - `GET /` → `200` `text/plain` body `hello`
  - `GET /json` → `200` `application/json` body
    `{"message":"hello","ok":true}`
- **Load:** `benchmarks/loadgen.rs` — HTTP/1.1 keep-alive, one loopback TCP
  connection per worker, one in-flight request per connection (no pipelining).
  Fixed measurement window, 2 s warmup + 5 s measured per configuration.
  Warmup errors and measured errors are reported separately; socket read/write
  timeout is 5 s; throughput is total measured requests divided by the fixed
  5 s window (`wall_s` reports when all worker threads joined).
- **Server configs:**
  - Bun v1.4.5 `Bun.serve` (single process, default settings)
  - Levitate 0.1.0 release plugin (`cargo build --release`) loaded by Levitas
    release `lv.exe` (v0.1.0)
  - FastAPI 0.168.3 + uvicorn 0.58.0 (Python 3.13.1, `uvicorn[standard]` with
    httptools 0.9.0; uvloop is not available on Windows), single worker,
    `--no-access-log --log-level warning --timeout-keep-alive 60`
- **Machine:** Intel Core i3-1005G1 @ 1.20 GHz (2 physical cores / 4 logical
  CPUs), 8 GB RAM, Windows 11 (10.0.26300).
- **Clean run:** 24/24 configurations completed with **0 measured errors and 0
  warmup errors**.

> **Caveat:** loopback benchmark on a small shared desktop machine (background
> apps were running, so absolute numbers drift ~10–20% between sessions).
> Client and server share the same 4 logical CPUs, and handlers are
> hello-world-level overhead benchmarks, not a scientific network test. Use
> the same harness on your own hardware for capacity planning.

## Results — clean run (2026-12-19)

Warmup 2 s, measured 5 s, zero errors across all cells.

### `GET /` — plaintext `hello`

| Connections | Bun req/s | Levitate req/s | FastAPI 1w req/s | Levitate vs Bun | Levitate vs FastAPI |
|---:|---:|---:|---:|---:|---:|
| 1 | 19,544 | 9,545 | 4,356 | 48.8% | 2.19× |
| 8 | 29,354 | 23,169 | 4,512 | 78.9% | 5.13× |
| 32 | 27,521 | 20,884 | 4,694 | 75.9% | 4.45× |
| 64 | 26,583 | 20,358 | 4,555 | 76.6% | 4.47× |

Latency (p50 / p99):

| Connections | Bun | Levitate | FastAPI 1w |
|---:|---:|---:|---:|
| 1 | 0.049 / 0.120 ms | 0.097 / 0.190 ms | 0.201 / 0.524 ms |
| 8 | 0.248 / 0.722 ms | 0.328 / 0.691 ms | 1.580 / 3.281 ms |
| 32 | 1.049 / 2.286 ms | 1.435 / 2.431 ms | 6.774 / 9.028 ms |
| 64 | 2.229 / 3.896 ms | 2.987 / 4.726 ms | 13.519 / 21.946 ms |

### `GET /json` — `{"message":"hello","ok":true}`

| Connections | Bun req/s | Levitate req/s | FastAPI 1w req/s | Levitate vs Bun | Levitate vs FastAPI |
|---:|---:|---:|---:|---:|---:|
| 1 | 19,435 | 9,617 | 3,934 | 49.5% | 2.44× |
| 8 | 28,540 | 22,007 | 4,016 | 77.1% | 5.48× |
| 32 | 27,612 | 20,309 | 4,093 | 73.6% | 4.96× |
| 64 | 25,758 | 17,978 | 4,175 | 69.8% | 4.31× |

Latency (p50 / p99):

| Connections | Bun | Levitate | FastAPI 1w |
|---:|---:|---:|---:|
| 1 | 0.051 / 0.111 ms | 0.098 / 0.186 ms | 0.222 / 0.592 ms |
| 8 | 0.259 / 0.619 ms | 0.347 / 0.716 ms | 1.797 / 3.222 ms |
| 32 | 1.067 / 1.922 ms | 1.458 / 2.787 ms | 7.699 / 11.143 ms |
| 64 | 2.309 / 3.795 ms | 3.402 / 6.377 ms | 15.044 / 19.104 ms |

## Findings

- **Peak throughput:** Bun **~29.4k req/s**, Levitate **~23.2k req/s**,
  FastAPI 1 worker **~4.7k req/s**.
- **Levitate vs Bun:** at 8–64 concurrent connections Levitate sustains
  **~70–79% of Bun** on this machine; single-connection latency is ~2× Bun's
  (cross-thread handoff + callback invocation + plugin ABI value wrapping).
- **Levitate vs FastAPI:** Levitate is **~4.3–5.5× faster** than single-worker
  FastAPI across concurrency levels, and **~2.2–2.4×** faster at one
  connection. FastAPI's request rate is almost flat (~4.0–4.7k req/s) while
  p50 latency grows linearly with concurrency (14–15 ms p50 at c=64 vs
  ~0.20 ms at c=1).
- **JSON vs text:** all three handle JSON at essentially the same rate as
  plaintext at low/moderate concurrency; Levitate's JSON route is slightly
  slower than plaintext at c=64 (17.9k vs 20.4k).
- **Scaling shape:** Levitate flattens around 20–23k req/s because hyper runs
  connections concurrently while script callbacks are sequential on the single
  Levitas isolate thread. Bun also flattens around 26–29k on this 2-core/4-thread
  CPU; FastAPI 1 worker is single-threaded by design.

### FastAPI multi-worker note (Windows)

`fastapi-2w` / `fastapi-4w` were measured separately; on this Windows box
uvicorn multi-process workers reached ~7–10k req/s at best, but repeated runs
showed intermittent connection resets/timeouts under high-concurrency
keep-alive load (for example 2 workers at c=32/64 had 15–26 errors/run).
uvicorn's multi-worker socket sharing is not as stable on Windows as on Linux,
so the clean single-worker table above is the reliable comparison. On
Linux/macOS, `uvicorn[standard]` also uses uvloop, which would substantially
improve FastAPI numbers there.
