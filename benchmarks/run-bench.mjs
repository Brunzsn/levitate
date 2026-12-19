#!/usr/bin/env bun
/**
 * Levitate / Bun.serve / FastAPI localhost benchmark orchestrator.
 *
 * Usage:
 *   cargo build --release
 *   bun benchmarks/run-bench.mjs [--duration 5] [--warmup 2]
 *                                [--connections 1,8,32,64]
 *                                [--routes /,/json]
 *                                [--servers bun,levitate,fastapi-1w,fastapi-2w,fastapi-4w]
 *                                [--fastapi-python path/to/python]
 *                                [--output benchmarks/results.json]
 *
 * Servers:
 *   bun                 benchmarks/bun-server.ts                (port 39002)
 *   levitate            benchmarks/levitate-server/main.lv     (port 39001)
 *   fastapi[-Nw]        uvicorn + benchmarks/fastapi_server.py (port 39002 + N)
 *                       N defaults to 1; use --fastapi-python or
 *                       FASTAPI_PYTHON for the Python interpreter with
 *                       fastapi and uvicorn[standard] installed.
 *
 * Requires:
 *   - Bun (runs this script and benchmarks/bun-server.ts)
 *   - rustc (compiles benchmarks/loadgen.rs, std-only)
 *   - release build of the Levitate plugin in target/release
 *   - a Levitas release binary at ../Levitas/target/release/lv[.exe]
 *     (override with LV_BIN=/path/to/lv)
 */
import { spawnSync } from "node:child_process";
import {
  copyFileSync,
  existsSync,
  mkdirSync,
  writeFileSync,
} from "node:fs";
import { cpus, platform, release, totalmem } from "node:os";
import { join, resolve } from "node:path";

const root = resolve(import.meta.dir, "..");
const isWindows = platform() === "win32";

function parseArgs(argv) {
  const options = {
    duration: 5,
    warmup: 2,
    connections: [1, 8, 32, 64],
    routes: ["/", "/json"],
    servers: ["bun", "levitate"],
    fastapiPython: process.env.FASTAPI_PYTHON ?? "python",
    output: null,
  };
  for (let index = 0; index < argv.length; index += 1) {
    const arg = argv[index];
    const next = () => {
      index += 1;
      if (index >= argv.length) throw new Error(`missing value for ${arg}`);
      return argv[index];
    };
    switch (arg) {
      case "--duration":
        options.duration = Number(next());
        break;
      case "--warmup":
        options.warmup = Number(next());
        break;
      case "--connections":
        options.connections = next().split(/[,\s]+/).map((value) => Number(value.trim())).filter(Boolean);
        break;
      case "--routes":
        options.routes = next().split(/[,\s]+/).map((value) => value.trim()).filter(Boolean);
        break;
      case "--servers":
        options.servers = next().split(/[,\s]+/).map((value) => value.trim()).filter(Boolean);
        break;
      case "--fastapi-python":
        options.fastapiPython = next();
        break;
      case "--output":
        options.output = resolve(next());
        break;
      case "--help":
      case "-h":
        console.log("usage: bun benchmarks/run-bench.mjs [--duration 5] [--warmup 2] [--connections 1,8,32,64] [--routes /,/json] [--servers bun,levitate,fastapi-1w] [--fastapi-python python] [--output file.json]");
        process.exit(0);
        break;
      default:
        throw new Error(`unknown argument ${arg}`);
    }
  }
  if (!(options.duration > 0)) throw new Error("--duration must be positive");
  if (!(options.warmup >= 0)) throw new Error("--warmup must be zero or positive");
  if (options.connections.some((value) => !(value > 0))) throw new Error("connections must be positive integers");
  return options;
}

function parseServerSpec(name, fastapiPython) {
  if (name === "bun") {
    return { server: "bun", kind: "bun", port: 39002, workers: null, python: null };
  }
  if (name === "levitate") {
    return { server: "levitate", kind: "levitate", port: 39001, workers: null, python: null };
  }
  const match = /^fastapi(?:-(\d+)w)?$/.exec(name);
  if (match) {
    const workers = match[1] ? Number(match[1]) : 1;
    if (!Number.isInteger(workers) || workers < 1 || workers > 64) {
      throw new Error(`invalid FastAPI worker count in ${name}`);
    }
    return {
      server: workers === 1 ? "fastapi-1w" : `fastapi-${workers}w`,
      kind: "fastapi",
      port: 39002 + workers,
      workers,
      python: fastapiPython,
    };
  }
  throw new Error(`unknown server ${name}; expected bun, levitate, fastapi or fastapi-Nw`);
}

function buildLoadgen() {
  const source = join(root, "benchmarks", "loadgen.rs");
  const binary = join(root, "benchmarks", isWindows ? ".loadgen.exe" : ".loadgen");
  const result = spawnSync(
    "rustc",
    ["--edition=2021", "-O", source, "-o", binary],
    { cwd: root, stdio: "inherit" },
  );
  if (result.status !== 0) {
    throw new Error("failed to compile benchmarks/loadgen.rs with rustc");
  }
  return binary;
}

function prepareLevitateServer() {
  const ext = isWindows ? "dll" : platform() === "darwin" ? "dylib" : "so";
  const builtName = isWindows ? "levitate.dll" : `liblevitate.${ext}`;
  const builtPath = join(root, "target", "release", builtName);
  if (!existsSync(builtPath)) {
    throw new Error(`missing ${builtPath}; run: cargo build --release`);
  }
  const srcDir = join(root, "benchmarks", "levitate-server", "src");
  mkdirSync(srcDir, { recursive: true });
  const destPath = join(srcDir, `liblevitate.${ext}`);
  copyFileSync(builtPath, destPath);

  const lv = process.env.LV_BIN ?? resolve(root, "..", "Levitas", "target", "release", isWindows ? "lv.exe" : "lv");
  if (!existsSync(lv)) {
    throw new Error(`missing Levitas release binary ${lv}; set LV_BIN or build Levitas`);
  }
  return lv;
}

function checkFastapi(python) {
  const check = spawnSync(
    python,
    ["-c", "import fastapi, uvicorn; print(fastapi.__version__ + '|' + uvicorn.__version__)"],
    { encoding: "utf8" },
  );
  if (check.status !== 0) {
    throw new Error(
      `FastAPI dependencies are not importable with '${python}' (${(check.stderr || check.error || "").toString().trim()}); ` +
      "install fastapi and uvicorn[standard] and pass --fastapi-python or set FASTAPI_PYTHON",
    );
  }
  const [fastapiVersion, uvicornVersion] = check.stdout.trim().split("|");
  return { fastapiVersion, uvicornVersion };
}

function startServer(spec, lvBinary) {
  const shared = { cwd: root, stdout: "ignore", stderr: "ignore" };
  let child;
  if (spec.kind === "bun") {
    child = Bun.spawn(
      [process.execPath, join(root, "benchmarks", "bun-server.ts")],
      { ...shared, env: { ...process.env, PORT: String(spec.port) } },
    );
  } else if (spec.kind === "levitate") {
    child = Bun.spawn(
      [lvBinary, "run", "main.lv"],
      { ...shared, cwd: join(root, "benchmarks", "levitate-server") },
    );
  } else {
    const args = [
      spec.python,
      "-m",
      "uvicorn",
      "fastapi_server:app",
      "--app-dir",
      "benchmarks",
      "--host",
      "127.0.0.1",
      "--port",
      String(spec.port),
      "--no-access-log",
      "--log-level",
      "warning",
      "--timeout-keep-alive",
      "60",
    ];
    if (spec.workers > 1) {
      args.push("--workers", String(spec.workers));
    }
    child = Bun.spawn(args, shared);
  }
  return { ...spec, child };
}

async function stopServer(handle) {
  const child = handle?.child;
  if (!child) return;
  if (child.exitCode === null) {
    if (isWindows) {
      // Kill the whole tree: multi-worker uvicorn children hold inherited
      // handles and a bare kill(parent) leaves them running.
      spawnSync("taskkill", ["/PID", String(child.pid), "/T", "/F"], { stdio: "ignore" });
    } else {
      try {
        child.kill();
      } catch {}
    }
  }
  await Promise.race([child.exited.catch(() => {}), Bun.sleep(2500)]);
  if (child.exitCode === null) {
    try {
      child.kill(9);
    } catch {}
    await Promise.race([child.exited.catch(() => {}), Bun.sleep(1500)]);
  }
  await Bun.sleep(150);
}

async function waitReady(handle) {
  const deadline = Date.now() + 25000;
  const base = `http://127.0.0.1:${handle.port}`;
  let ready = false;
  while (Date.now() < deadline) {
    if (handle.child.exitCode !== null) {
      throw new Error(`${handle.server} exited before becoming ready (code ${handle.child.exitCode})`);
    }
    try {
      const textRes = await fetch(base + "/");
      const textBody = await textRes.text();
      const jsonRes = await fetch(base + "/json");
      const jsonBody = await jsonRes.json();
      if (
        textRes.status === 200 &&
        textBody === "hello" &&
        jsonRes.status === 200 &&
        jsonBody?.message === "hello" &&
        jsonBody?.ok === true
      ) {
        ready = true;
        break;
      }
    } catch {}
    await Bun.sleep(50);
  }
  if (!ready) {
    throw new Error(`${handle.server} did not become ready on port ${handle.port}`);
  }
  if (handle.kind === "fastapi" && handle.workers > 1) {
    // The listening socket answers as soon as the first worker is up; let
    // the remaining multiprocessing workers finish importing before timing.
    await Bun.sleep(4000);
  }
}

async function runLoad({ loadgen, port, route, connections, duration, warmup }) {
  const child = Bun.spawn(
    [
      loadgen,
      `127.0.0.1:${port}`,
      route,
      String(connections),
      String(duration),
      String(warmup),
    ],
    { cwd: root, stdout: "pipe", stderr: "pipe" },
  );
  const stdout = await new Response(child.stdout).text();
  const stderr = await new Response(child.stderr).text();
  const code = await child.exited;
  if (code !== 0) {
    throw new Error(`loadgen failed (${code}) for ${route} c=${connections}: ${stderr}`);
  }
  try {
    return JSON.parse(stdout.trim());
  } catch {
    throw new Error(`invalid loadgen output: ${JSON.stringify(stdout)}`);
  }
}

const options = parseArgs(process.argv.slice(2));
const specs = options.servers.map((name) => parseServerSpec(name, options.fastapiPython));
const seenServers = new Set();
for (const spec of specs) {
  if (seenServers.has(spec.server)) throw new Error(`duplicate server ${spec.server}`);
  seenServers.add(spec.server);
}

const loadgen = buildLoadgen();
const lvBinary = specs.some((spec) => spec.kind === "levitate") ? prepareLevitateServer() : null;
const fastapiVersions = specs.some((spec) => spec.kind === "fastapi") ? checkFastapi(options.fastapiPython) : null;

const metadata = {
  timestamp: new Date().toISOString(),
  platform: `${platform()} ${release()}`,
  cpu: cpus()[0]?.model ?? "unknown",
  logicalCpus: cpus().length,
  memoryBytes: totalmem(),
  bunVersion: Bun.version,
  ...(fastapiVersions ?? {}),
  durationSeconds: options.duration,
  warmupSeconds: options.warmup,
  connections: options.connections,
  routes: options.routes,
  servers: specs.map((spec) => ({
    name: spec.server,
    kind: spec.kind,
    workers: spec.workers,
    port: spec.port,
  })),
  note: "Localhost loopback; client and server share the same machine.",
};

console.log(`Benchmark: ${metadata.cpu}, ${metadata.logicalCpus} logical CPUs, Bun ${metadata.bunVersion}` + (fastapiVersions ? `, FastAPI ${fastapiVersions.fastapiVersion}, uvicorn ${fastapiVersions.uvicornVersion}` : ""));
console.log(`warmup=${options.warmup}s measured=${options.duration}s connections=${options.connections.join(",")} routes=${options.routes.join(",")}`);
console.log(`servers=${specs.map((spec) => spec.server).join(",")}`);

const results = [];
for (const spec of specs) {
  const handle = startServer(spec, lvBinary);
  try {
    await waitReady(handle);
    for (const route of options.routes) {
      for (const connections of options.connections) {
        const result = await runLoad({
          loadgen,
          port: handle.port,
          route,
          connections,
          duration: options.duration,
          warmup: options.warmup,
        });
        results.push({ server: spec.server, ...result });
        console.log(
          `${spec.server.padEnd(12)} ${String(route).padEnd(6)} c=${String(connections).padEnd(3)} ` +
          `${String(Math.round(result.rps)).padStart(7)} req/s  ` +
          `p50=${result.p50_ms.toFixed(3)}ms p99=${result.p99_ms.toFixed(3)}ms errors=${result.errors}` + (result.warmup_errors ? ` warmup_errors=${result.warmup_errors}` : ""),
        );
      }
    }
  } finally {
    await stopServer(handle);
  }
}

const summary = {};
for (const result of results) {
  const key = `${result.path} c=${result.connections}`;
  summary[key] ??= {};
  summary[key][result.server] = {
    rps: result.rps,
    p50_ms: result.p50_ms,
    p99_ms: result.p99_ms,
    errors: result.errors,
  };
}
console.log("\nSummary (req/s, p50 ms, p99 ms):");
for (const [key, entry] of Object.entries(summary)) {
  console.log(`  ${key}`);
  for (const [server, value] of Object.entries(entry)) {
    console.log(
      `    ${server.padEnd(12)} ${String(Math.round(value.rps)).padStart(7)} req/s  p50=${value.p50_ms.toFixed(3)}ms p99=${value.p99_ms.toFixed(3)}ms errors=${value.errors}`,
    );
  }
}

const payload = { metadata, results, summary };
if (options.output) {
  writeFileSync(options.output, JSON.stringify(payload, null, 2) + "\n");
  console.log(`\nWrote ${options.output}`);
}
