//! Ecosystem performance comparison: fetch-kit (middleware stack) vs raw
//! reqwest, JSON GET against a loopback fixture server.
//!
//! Scope: client-side overhead only (middleware chain + JSON parse). Not
//! network throughput. The fixture server is a raw TCP listener serving a
//! fixed JSON payload — no HTTP framework dependency.
//!
//! Input scale (ROADMAP 27Q2-S1): payloads are generated in-bench, no
//! checked-in fixtures. `bench_ecosystem` keeps the legacy ~55 B toy
//! object as the entry point; `bench_ecosystem_scale` measures
//! feed-realistic payload tiers — 10 KiB / 100 KiB / 1 MiB JSON documents
//! (feed item lists) — per client.

// Bench fixtures intentionally `expect()`: a setup failure should abort
// the bench run visibly rather than silently skip.
#![allow(clippy::expect_used)]

use criterion::{BenchmarkId, Criterion, Throughput, black_box, criterion_group, criterion_main};
use std::io::{Read, Write};
use std::net::TcpListener;
use std::sync::Arc;

const PAYLOAD: &str = r#"{"id":42,"name":"bench","active":true,"tags":["a","b"]}"#;

/// Feed-realistic payload tiers for `bench_ecosystem_scale`.
const SCALE_TIERS: &[(usize, &str)] = &[
    (10 * 1024, "10KiB"),
    (100 * 1024, "100KiB"),
    (1024 * 1024, "1MiB"),
];

/// Deterministic feed JSON generator: an item list grown until the body
/// reaches `target_bytes`. Construction happens in bench setup, outside
/// the timed section.
fn gen_feed_json(target_bytes: usize) -> String {
    let mut body = String::with_capacity(target_bytes + 256);
    body.push_str(r#"{"feed":"bench","items":["#);
    let mut i = 0usize;
    while body.len() < target_bytes {
        if i > 0 {
            body.push(',');
        }
        body.push_str(&format!(
            r#"{{"id":{i},"name":"item-{i}","active":true,"score":{:.3},"tags":["a","b","c"]}}"#,
            (i % 997) as f64 / 7.0
        ));
        i += 1;
    }
    body.push_str("]}");
    body
}

struct FixtureServer {
    addr: std::net::SocketAddr,
    shutdown: Arc<std::sync::atomic::AtomicBool>,
    handle: Option<std::thread::JoinHandle<()>>,
}

impl FixtureServer {
    fn start() -> (String, Self) {
        Self::start_with_payload(PAYLOAD)
    }

    fn start_with_payload(payload: &str) -> (String, Self) {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bench fixture bind");
        let addr = listener.local_addr().expect("addr");
        let shutdown = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let flag = shutdown.clone();
        let payload = payload.to_string();
        let handle = std::thread::spawn(move || {
            loop {
                if flag.load(std::sync::atomic::Ordering::Relaxed) {
                    break;
                }
                if let Ok((mut stream, _)) = listener.accept() {
                    if flag.load(std::sync::atomic::Ordering::Relaxed) {
                        break;
                    }
                    let mut buf = [0u8; 4096];
                    let _ = stream.read(&mut buf);
                    let resp = format!(
                        "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{payload}",
                        payload.len()
                    );
                    let _ = stream.write_all(resp.as_bytes());
                    let _ = stream.flush();
                }
            }
        });
        (
            format!("http://{addr}"),
            FixtureServer {
                addr,
                shutdown,
                handle: Some(handle),
            },
        )
    }
}

impl Drop for FixtureServer {
    fn drop(&mut self) {
        self.shutdown
            .store(true, std::sync::atomic::Ordering::Relaxed);
        // Wake the blocking accept() so the server thread observes the flag;
        // joining an idle listener thread deadlocks otherwise.
        let _ = std::net::TcpStream::connect(self.addr);
        if let Some(h) = self.handle.take() {
            let _ = h.join();
        }
    }
}

fn bench_ecosystem(c: &mut Criterion) {
    let (_base, _server) = FixtureServer::start();
    let base = _base.clone();

    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("bench runtime");

    let fk_client = fetch_kit::Client::builder().base_url(base.clone()).build();

    let rw_client = reqwest::Client::builder().build().expect("client");

    let mut group = c.benchmark_group("ecosystem_json_get");
    group.sample_size(50);
    group.measurement_time(std::time::Duration::from_secs(15));

    group.bench_function("fetch-kit", |b| {
        b.iter(|| {
            runtime.block_on(async {
                let resp = fk_client.get("/json").send().await.expect("send");
                let _ = black_box(resp.json::<serde_json::Value>().await);
            })
        })
    });

    group.bench_function("raw-reqwest", |b| {
        b.iter(|| {
            runtime.block_on(async {
                let resp = rw_client
                    .get(format!("{base}/json"))
                    .send()
                    .await
                    .expect("send");
                let _ = black_box(resp.json::<serde_json::Value>().await);
            })
        })
    });

    group.finish();
}

fn bench_ecosystem_scale(c: &mut Criterion) {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("bench runtime");

    let mut group = c.benchmark_group("ecosystem_json_get_scale");
    for &(target, label) in SCALE_TIERS {
        // Payload + clients + fixture server are setup (untimed); each
        // tier gets a fresh server serving exactly that payload.
        let payload = gen_feed_json(target);
        let (_base, server) = FixtureServer::start_with_payload(&payload);
        let base = _base.clone();

        group.throughput(Throughput::Bytes(payload.len() as u64));
        group.sample_size(20);
        group.measurement_time(std::time::Duration::from_secs(5));

        let fk_client = fetch_kit::Client::builder().base_url(base.clone()).build();

        let rw_client = reqwest::Client::builder().build().expect("client");

        group.bench_function(BenchmarkId::new("fetch-kit", label), |b| {
            b.iter(|| {
                runtime.block_on(async {
                    let resp = fk_client.get("/json").send().await.expect("send");
                    let _ = black_box(resp.json::<serde_json::Value>().await);
                })
            })
        });

        group.bench_function(BenchmarkId::new("raw-reqwest", label), |b| {
            b.iter(|| {
                runtime.block_on(async {
                    let resp = rw_client
                        .get(format!("{base}/json"))
                        .send()
                        .await
                        .expect("send");
                    let _ = black_box(resp.json::<serde_json::Value>().await);
                })
            })
        });

        drop(fk_client);
        drop(rw_client);
        drop(server);
    }
    group.finish();
}

criterion_group!(benches, bench_ecosystem, bench_ecosystem_scale);
criterion_main!(benches);
