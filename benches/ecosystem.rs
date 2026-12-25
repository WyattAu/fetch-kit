//! Ecosystem performance comparison: fetch-kit (middleware stack) vs raw
//! reqwest, JSON GET against a loopback fixture server.
//!
//! Scope: client-side overhead only (middleware chain + JSON parse). Not
//! network throughput. The fixture server is a raw TCP listener serving a
//! fixed JSON payload — no HTTP framework dependency.

use criterion::{black_box, criterion_group, criterion_main, Criterion};
use std::io::{Read, Write};
use std::net::TcpListener;
use std::sync::Arc;

const PAYLOAD: &str = r#"{"id":42,"name":"bench","active":true,"tags":["a","b"]}"#;

struct FixtureServer {
    shutdown: Arc<std::sync::atomic::AtomicBool>,
    handle: Option<std::thread::JoinHandle<()>>,
}

impl FixtureServer {
    fn start(count: usize) -> (String, Self) {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bench fixture bind");
        let addr = listener.local_addr().expect("addr");
        let shutdown = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let flag = shutdown.clone();
        let handle = std::thread::spawn(move || {
            for _ in 0..count {
                if flag.load(std::sync::atomic::Ordering::Relaxed) {
                    break;
                }
                if let Ok((mut stream, _)) = listener.accept() {
                    let mut buf = [0u8; 4096];
                    let _ = stream.read(&mut buf);
                    let resp = format!(
                        "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{PAYLOAD}",
                        PAYLOAD.len()
                    );
                    let _ = stream.write_all(resp.as_bytes());
                    let _ = stream.flush();
                }
            }
        });
        (
            format!("http://{addr}"),
            FixtureServer { shutdown, handle: Some(handle) },
        )
    }
}

impl Drop for FixtureServer {
    fn drop(&mut self) {
        self.shutdown
            .store(true, std::sync::atomic::Ordering::Relaxed);
        if let Some(h) = self.handle.take() {
            let _ = h.join();
        }
    }
}

fn bench_ecosystem(c: &mut Criterion) {
    let (_base, server) = FixtureServer::start(50_000);
    let base = _base.clone();

    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("bench runtime");

    let fk_client = fetch_kit::Client::builder()
        .base_url(base.clone())
        .build();

    let rw_client = reqwest::Client::builder().build().expect("client");

    let mut group = c.benchmark_group("ecosystem_json_get");
    group.sample_size(50);
    group.measurement_time(std::time::Duration::from_secs(15));

    group.bench_function("fetch-kit", |b| {
        b.iter(|| {
            runtime.block_on(async {
                let resp = fk_client
                    .get("/json")
                    .send()
                    .await
                    .expect("send");
                let _ = black_box(
                    resp.json::<serde_json::Value>().await,
                );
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

criterion_group!(benches, bench_ecosystem);
criterion_main!(benches);
