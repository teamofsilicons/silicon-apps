use axum::{
    Json,
    extract::{MatchedPath, Request},
    middleware::Next,
    response::{IntoResponse, Response},
};
use serde_json::json;
use std::{
    collections::BTreeMap,
    process::Command,
    sync::{
        Mutex, OnceLock,
        atomic::{AtomicU64, Ordering},
    },
    time::Instant,
};

struct Metrics {
    started: Instant,
    total: AtomicU64,
    by_endpoint: Mutex<BTreeMap<String, u64>>,
}
static METRICS: OnceLock<Metrics> = OnceLock::new();
fn metrics() -> &'static Metrics {
    METRICS.get_or_init(|| Metrics {
        started: Instant::now(),
        total: AtomicU64::new(0),
        by_endpoint: Mutex::new(BTreeMap::new()),
    })
}
fn record(endpoint: String) {
    let m = metrics();
    m.total.fetch_add(1, Ordering::Relaxed);
    if let Ok(mut by) = m.by_endpoint.lock() {
        *by.entry(endpoint).or_default() += 1;
    }
}
fn proc_bytes(file: &str, key: &str) -> Option<u64> {
    std::fs::read_to_string(file)
        .ok()?
        .lines()
        .find_map(|line| {
            let (name, value) = line.split_once(':')?;
            (name.trim() == key)
                .then(|| value.split_whitespace().next()?.parse::<u64>().ok())
                .flatten()
        })
        .map(|kb| kb.saturating_mul(1024))
}
fn memory() -> (Option<u64>, Option<u64>) {
    (
        proc_bytes("/proc/self/status", "VmRSS"),
        proc_bytes("/proc/meminfo", "MemTotal"),
    )
}
fn storage() -> (Option<u64>, Option<u64>) {
    let Ok(output) = Command::new("df").args(["-kP", "/"]).output() else {
        return (None, None);
    };
    let Some(line) = String::from_utf8_lossy(&output.stdout)
        .lines()
        .nth(1)
        .map(str::to_owned)
    else {
        return (None, None);
    };
    let fields: Vec<_> = line.split_whitespace().collect();
    if fields.len() < 3 {
        return (None, None);
    }
    let total = fields[1]
        .parse::<u64>()
        .ok()
        .map(|v| v.saturating_mul(1024));
    let used = fields[2]
        .parse::<u64>()
        .ok()
        .map(|v| v.saturating_mul(1024));
    (used, total)
}

pub async fn count(req: Request, next: Next) -> Response {
    let path = req.uri().path().to_owned();
    let method = req.method().clone();
    let endpoint = req
        .extensions()
        .get::<MatchedPath>()
        .map(|p| p.as_str().to_owned())
        .unwrap_or(path.clone());
    let response = next.run(req).await;
    if path != "/health" && path != "/healthz" && path != "/readyz" {
        record(format!("{method} {endpoint}"));
    }
    response
}

pub async fn health() -> impl IntoResponse {
    let m = metrics();
    let (memory_used, memory_total) = memory();
    let (storage_used, storage_total) = storage();
    Json(
        json!({"status":"ok","service":"silicon-apps","version":env!("CARGO_PKG_VERSION"),"uptime_seconds":m.started.elapsed().as_secs(),"memory":{"used_bytes":memory_used,"total_bytes":memory_total},"storage":{"used_bytes":storage_used,"total_bytes":storage_total},"requests_total":m.total.load(Ordering::Relaxed),"requests_by_endpoint":m.by_endpoint.lock().map(|v|v.clone()).unwrap_or_default(),"process":{"pid":std::process::id()}}),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn health_metrics_have_counts() {
        record("GET /test".into());
        assert!(metrics().total.load(Ordering::Relaxed) > 0);
    }
}
