use super::{Api, output, project_at, run};
use serde_json::{Value, json};
use std::fs;
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::thread;
use std::time::{Duration, Instant};
use tempfile::TempDir;

const LIST: &str = "/_ingest/pipeline";
const ADD: &[&str] = &["add", "es", "ingest_pipelines", "d", "c", "b", "a"];
const FETCH: &[&str] = &["fetch", "es", "ingest_pipelines"];

fn pipelines() -> Value {
    json!({"a": {}, "b": {}, "c": {}, "d": {}})
}

fn edit(path: &Path, change: impl FnOnce(&mut serde_yaml::Value)) {
    let mut document = serde_yaml::from_slice(&fs::read(path).unwrap()).unwrap();
    change(&mut document);
    fs::write(path, serde_yaml::to_string(&document).unwrap()).unwrap();
}

fn configure(project: &TempDir, limit: usize, concurrency: &str) {
    let metadata = project.path().join(".taku");
    edit(&metadata.join("project.yaml"), |project| {
        project["max_requests"] = limit.into();
    });
    edit(
        &metadata.join("applications/elasticsearch/version-9.yaml"),
        |catalog| {
            let ops = &mut catalog["resource_types"]["ingest_pipelines"][0]["operations"];
            // Exercise the Read fallback even when the built-in List hydrates.
            ops["list"].as_mapping_mut().unwrap().remove("hydrates");
            ops["read"]["concurrency"] = concurrency.into();
            ops["read"]["extract_missing"] = "conflict".into();
        },
    );
}

#[derive(Default)]
struct Requests {
    active: AtomicUsize,
    peak: AtomicUsize,
}

impl Requests {
    fn reply(&self, path: &str, expected: usize) -> Value {
        if path != LIST {
            let count = self
                .active
                .fetch_add(1, Ordering::SeqCst)
                .checked_add(1)
                .unwrap();
            self.peak.fetch_max(count, Ordering::SeqCst);
            let start = Instant::now();
            while self.peak.load(Ordering::SeqCst) < expected
                && start.elapsed() < Duration::from_secs(2)
            {
                thread::sleep(Duration::from_millis(2));
            }
            // Give a later request the chance to finish before the first.
            let delay = if path.ends_with("/a") { 50 } else { 10 };
            thread::sleep(Duration::from_millis(delay));
            self.active.fetch_sub(1, Ordering::SeqCst);
        }
        pipelines()
    }
}

fn verify_reads(limit: usize, concurrency: &str, expected: usize) {
    let requests = Arc::new(Requests::default());
    let recorder = requests.clone();
    let api = Api::start(move |path| recorder.reply(path, expected));
    let project = project_at(&api.url);
    configure(&project, limit, concurrency);
    for args in [ADD, FETCH] {
        let report = run(&project, args);
        let ids: Vec<_> = report["result"]
            .as_array()
            .unwrap()
            .iter()
            .map(|row| &row["id"])
            .collect();
        assert_eq!(ids, ["a", "b", "c", "d"]);
        assert_eq!(
            requests.peak.swap(0, Ordering::SeqCst),
            expected,
            "{args:?}"
        );
    }
    let status = run(&project, &["status", "es", "ingest_pipelines"]);
    for row in status["result"].as_array().unwrap() {
        assert_eq!(row["state"], "in_sync");
    }
}

#[test]
fn add_and_fetch_bound_parallel_reads_and_preserve_order() {
    verify_reads(2, "parallel", 2);
}

#[test]
fn serial_reads_remain_serial_with_multiple_workers() {
    verify_reads(3, "serial", 1);
}

#[test]
fn a_single_worker_disables_parallel_reads() {
    verify_reads(1, "parallel", 1);
}

#[test]
fn read_failures_are_reported_in_input_order_without_partial_writes() {
    let api = Api::start(|path| {
        if path == LIST {
            return pipelines();
        }
        if path.ends_with("/a") {
            thread::sleep(Duration::from_millis(50));
        }
        json!({})
    });
    let project = project_at(&api.url);
    configure(&project, 3, "parallel");
    let add = output(&project, ADD);
    assert!(!add.status.success());
    assert!(String::from_utf8_lossy(&add.stderr).contains("Resource a conflicted"));
    let directory = project.path().join("es/ingest_pipelines");
    assert!(!directory.exists());
    fs::create_dir_all(&directory).unwrap();
    for id in ["a", "b", "c", "d"] {
        let file = directory.join(format!("{id}.json"));
        fs::write(file, json!({"id": id}).to_string()).unwrap();
    }
    let fetch = output(&project, FETCH);
    assert!(!fetch.status.success());
    assert!(String::from_utf8_lossy(&fetch.stderr).contains("conflict for a"));
    assert!(
        !project
            .path()
            .join(".taku/cache/test/es/ingest_pipelines.yaml")
            .exists()
    );
}
