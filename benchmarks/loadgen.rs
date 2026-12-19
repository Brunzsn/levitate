//! Minimal std-only HTTP/1.1 keep-alive load generator used for the
//! Levitate benchmarks. No external crates: compile with
//!   rustc --edition=2021 -O benchmarks/loadgen.rs -o benchmarks/.loadgen
//!
//! Usage:
//!   loadgen <host:port> <path> <connections> <seconds> [warmup_seconds]
//!
//! Prints one JSON line with request count, errors, throughput, and latency
//! percentiles for successful measured requests.

use std::io::{Read, Write};
use std::net::TcpStream;
use std::sync::{Arc, Barrier, Mutex};
use std::thread;
use std::time::{Duration, Instant};

struct Stats {
    requests: u64,
    errors: u64,
    warmup_errors: u64,
    latencies_ns: Vec<u64>,
}

fn find_header_end(buffer: &[u8]) -> Option<usize> {
    buffer.windows(4).position(|window| window == b"\r\n\r\n")
}

fn header_value<'a>(headers: &'a str, name: &str) -> Option<&'a str> {
    for line in headers.split("\r\n").skip(1) {
        if let Some((key, value)) = line.split_once(':') {
            if key.trim().eq_ignore_ascii_case(name) {
                return Some(value.trim());
            }
        }
    }
    None
}

fn find_chunked_end(body: &[u8]) -> Option<usize> {
    let mut pos = 0usize;
    loop {
        let rest = &body[pos..];
        let line_end = rest.windows(2).position(|w| w == b"\r\n")?;
        let line = &rest[..line_end];
        let size_text = std::str::from_utf8(line).ok()?;
        let size_part = size_text.split(';').next().unwrap_or("").trim();
        let size = usize::from_str_radix(size_part, 16).ok()?;
        pos += line_end + 2;
        if size == 0 {
            loop {
                let rest = &body[pos..];
                let line_end = rest.windows(2).position(|w| w == b"\r\n")?;
                let line = &rest[..line_end];
                pos += line_end + 2;
                if line.is_empty() {
                    return Some(pos);
                }
            }
        } else {
            if body.len() < pos + size + 2 {
                return None;
            }
            pos += size + 2;
        }
    }
}

/// Read one complete response, returning bytes consumed from buffer.
fn read_response(
    stream: &mut TcpStream,
    buffer: &mut Vec<u8>,
    temp: &mut [u8],
) -> Result<usize, String> {
    loop {
        if let Some(header_end) = find_header_end(buffer) {
            let head = std::str::from_utf8(&buffer[..header_end])
                .map_err(|_| "non-UTF-8 response headers".to_string())?;
            let body_start = header_end + 4;
            let chunked = header_value(head, "transfer-encoding")
                .map(|value| value.to_ascii_lowercase().contains("chunked"))
                .unwrap_or(false);
            if chunked {
                if let Some(body_end) = find_chunked_end(&buffer[body_start..]) {
                    return Ok(body_start + body_end);
                }
            } else if let Some(length_text) = header_value(head, "content-length") {
                let content_length: usize = length_text
                    .parse()
                    .map_err(|_| format!("invalid content-length '{}'", length_text))?;
                let total = body_start + content_length;
                if buffer.len() >= total {
                    return Ok(total);
                }
            } else if let Some(status_line) = head.lines().next() {
                let status = status_line
                    .split_whitespace()
                    .nth(1)
                    .and_then(|code| code.parse::<u16>().ok())
                    .unwrap_or(0);
                if status == 204 || status == 304 || (100..200).contains(&status) {
                    return Ok(body_start);
                }
                return Err("response has neither content-length nor chunked encoding".to_string());
            }
        }
        match stream.read(temp) {
            Ok(0) => return Err("connection closed before response completed".to_string()),
            Ok(read) => buffer.extend_from_slice(&temp[..read]),
            Err(error) => return Err(format!("read error: {}", error)),
        }
    }
}

fn connect(addr: &str) -> Result<TcpStream, String> {
    let stream = TcpStream::connect(addr).map_err(|error| format!("connect {}: {}", addr, error))?;
    let _ = stream.set_nodelay(true);
    let _ = stream.set_read_timeout(Some(Duration::from_secs(5)));
    let _ = stream.set_write_timeout(Some(Duration::from_secs(5)));
    Ok(stream)
}

fn worker(
    addr: String,
    request: String,
    deadline: Instant,
    measure: bool,
    stats: &mut Stats,
) {
    let mut stream = match connect(&addr) {
        Ok(stream) => stream,
        Err(_) => {
            stats.errors += 1;
            return;
        }
    };
    let mut buffer: Vec<u8> = Vec::with_capacity(8192);
    let mut temp = [0u8; 16384];
    while Instant::now() < deadline {
        let started = Instant::now();
        if let Err(_) = stream.write_all(request.as_bytes()) {
            stats.errors += 1;
            thread::sleep(Duration::from_millis(1));
            stream = match connect(&addr) {
                Ok(stream) => stream,
                Err(_) => break,
            };
            buffer.clear();
            continue;
        }
        match read_response(&mut stream, &mut buffer, &mut temp) {
            Ok(consumed) => {
                let elapsed = started.elapsed().as_nanos() as u64;
                if consumed >= buffer.len() {
                    buffer.clear();
                } else {
                    buffer.drain(..consumed);
                }
                if measure {
                    stats.requests += 1;
                    stats.latencies_ns.push(elapsed);
                }
            }
            Err(_) => {
                stats.errors += 1;
                thread::sleep(Duration::from_millis(1));
                stream = match connect(&addr) {
                    Ok(stream) => stream,
                    Err(_) => break,
                };
                buffer.clear();
            }
        }
    }
}

fn main() {
    let args: Vec<String> = std::env::args().collect();
    if args.len() < 5 {
        eprintln!("usage: {} <host:port> <path> <connections> <seconds> [warmup_seconds]", args[0]);
        std::process::exit(2);
    }
    let addr = args[1].clone();
    let path = args[2].clone();
    let connections: usize = args[3].parse().expect("integer connections");
    let seconds: f64 = args[4].parse().expect("number seconds");
    let warmup_seconds: f64 = args.get(5).and_then(|s| s.parse().ok()).unwrap_or(0.0);
    let request = format!(
        "GET {} HTTP/1.1\r\nHost: {}\r\nConnection: keep-alive\r\nUser-Agent: levitate-bench\r\nAccept: */*\r\n\r\n",
        path, addr
    );

    let prepared: Arc<Barrier> = Arc::new(Barrier::new(connections + 1));
    let warmup_done: Arc<Barrier> = Arc::new(Barrier::new(connections + 1));
    let measure_start: Arc<Mutex<Instant>> = Arc::new(Mutex::new(Instant::now()));
    let release: Arc<Barrier> = Arc::new(Barrier::new(connections + 1));
    let measure_deadline: Arc<Mutex<Instant>> = Arc::new(Mutex::new(Instant::now()));

    let mut handles = Vec::with_capacity(connections);
    for _ in 0..connections {
        let addr = addr.clone();
        let request = request.clone();
        let prepared = prepared.clone();
        let warmup_done = warmup_done.clone();
        let measure_start = measure_start.clone();
        let release = release.clone();
        let measure_deadline = measure_deadline.clone();
        handles.push(thread::spawn(move || {
            // Establish the keep-alive connection before timing starts.
            let mut stream = loop {
                match connect(&addr) {
                    Ok(stream) => break stream,
                    Err(error) => {
                        eprintln!("loadgen: {}", error);
                        thread::sleep(Duration::from_millis(50));
                    }
                }
            };
            prepared.wait();

            let mut warmup_errors = 0u64;
            let mut buffer: Vec<u8> = Vec::with_capacity(8192);
            let mut temp = [0u8; 16384];
            if warmup_seconds > 0.0 {
                let warmup_end = Instant::now() + Duration::from_secs_f64(warmup_seconds);
                while Instant::now() < warmup_end {
                    let mut ok = stream.write_all(request.as_bytes()).is_ok();
                    if ok {
                        match read_response(&mut stream, &mut buffer, &mut temp) {
                            Ok(consumed) => {
                                if consumed >= buffer.len() {
                                    buffer.clear();
                                } else {
                                    buffer.drain(..consumed);
                                }
                            }
                            Err(_) => ok = false,
                        }
                    }
                    if !ok {
                        warmup_errors += 1;
                        buffer.clear();
                        stream = match connect(&addr) {
                            Ok(stream) => stream,
                            Err(_) => {
                                thread::sleep(Duration::from_millis(1));
                                continue;
                            }
                        };
                    }
                }
            }
            warmup_done.wait();
            release.wait();
            let started = *measure_start.lock().unwrap();
            let deadline = *measure_deadline.lock().unwrap();
            let _ = started;
            let mut stats = Stats {
                requests: 0,
                errors: 0,
                warmup_errors,
                latencies_ns: Vec::new(),
            };
            buffer.clear();
            worker(addr, request, deadline, true, &mut stats);
            stats
        }));
    }

    prepared.wait();
    let warmup_started = Instant::now();
    warmup_done.wait();
    let warmup_elapsed = warmup_started.elapsed();
    let start = Instant::now();
    let deadline = start + Duration::from_secs_f64(seconds);
    *measure_start.lock().unwrap() = start;
    *measure_deadline.lock().unwrap() = deadline;
    release.wait();

    let mut total_requests = 0u64;
    let mut total_errors = 0u64;
    let mut total_warmup_errors = 0u64;
    let mut latencies: Vec<u64> = Vec::new();
    for handle in handles {
        let stats = handle.join().expect("worker thread");
        total_requests += stats.requests;
        total_errors += stats.errors;
        total_warmup_errors += stats.warmup_errors;
        latencies.extend_from_slice(&stats.latencies_ns);
    }
    // Throughput is over the fixed measurement window; a single stalled
    // connection that times out after the deadline must not shrink the
    // reported rate. wall_s reports how long all workers took to return.
    let elapsed = seconds;
    let wall = start.elapsed().as_secs_f64();
    let rps = if elapsed > 0.0 {
        total_requests as f64 / elapsed
    } else {
        0.0
    };
    latencies.sort_unstable();
    let percentile = |p: f64| -> f64 {
        if latencies.is_empty() {
            return 0.0;
        }
        let index = ((latencies.len() as f64 - 1.0) * p).round() as usize;
        latencies[index] as f64 / 1_000_000.0
    };
    println!(
        "{{\"connections\":{},\"path\":{},\"requests\":{},\"errors\":{},\"warmup_errors\":{},\"elapsed_s\":{:.4},\"wall_s\":{:.4},\"rps\":{:.1},\"p50_ms\":{:.3},\"p90_ms\":{:.3},\"p99_ms\":{:.3},\"max_ms\":{:.3},\"warmup_elapsed_s\":{:.3}}}",
        connections,
        json_string(&path),
        total_requests,
        total_errors,
        total_warmup_errors,
        elapsed,
        wall,
        rps,
        percentile(0.50),
        percentile(0.90),
        percentile(0.99),
        if latencies.is_empty() { 0.0 } else { *latencies.last().unwrap() as f64 / 1_000_000.0 },
        warmup_elapsed.as_secs_f64()
    );
}

fn json_string(value: &str) -> String {
    let mut out = String::with_capacity(value.len() + 2);
    out.push('"');
    for ch in value.chars() {
        match ch {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c => out.push(c),
        }
    }
    out.push('"');
    out
}
