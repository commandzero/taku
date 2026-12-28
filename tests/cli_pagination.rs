#![cfg(test)]

use assert_cmd::Command;
use serde_json::Value;
use std::process::Command as StdCommand;
use std::sync::{
    Arc, Mutex,
    atomic::{AtomicBool, Ordering},
};
use std::thread;
use std::time::Duration;
use tempfile::TempDir;
use tiny_http::{Header, Response, Server};

const CURSOR_PAGINATION: &str =
    "{kind: cursor, cursor_parameter: cursor, next_pointer: /next, max_pages: 2}";

struct Fake {
    url: String,
    requests: Arc<Mutex<Vec<String>>>,
    stop: Arc<AtomicBool>,
    thread: Option<thread::JoinHandle<()>>,
}

impl Fake {
    fn start(duplicate: bool) -> Self {
        Self::start_with(duplicate, false)
    }
    fn start_malformed() -> Self {
        Self::start_with(false, true)
    }
    fn start_with(duplicate: bool, malformed: bool) -> Self {
        let server = Server::http("127.0.0.1:0").unwrap();
        let url = format!("http://{}", server.server_addr());
        let requests = Arc::new(Mutex::new(Vec::new()));
        let recorded = requests.clone();
        let stop = Arc::new(AtomicBool::new(false));
        let ending = stop.clone();
        let thread = thread::spawn(move || {
            while !ending.load(Ordering::Relaxed) {
                let Some(request) = server.recv_timeout(Duration::from_millis(25)).unwrap() else {
                    continue;
                };
                recorded.lock().unwrap().push(request.url().to_owned());
                let body = if request.url() == "/" {
                    r#"{"version":{"number":"9.4.0"}}"#.to_owned()
                } else if malformed {
                    "{".to_owned()
                } else if request.url() == "/widgets" {
                    r#"{"items":[{"id":"a","name":"A"}],"next":"second"}"#.to_owned()
                } else {
                    let id = if duplicate { "a" } else { "b" };
                    format!(r#"{{"items":[{{"id":"{id}","name":"B"}}]}}"#)
                };
                request
                    .respond(Response::from_string(body).with_header(
                        Header::from_bytes("content-type", "application/json").unwrap(),
                    ))
                    .unwrap();
            }
        });
        Self {
            url,
            requests,
            stop,
            thread: Some(thread),
        }
    }
}

impl Drop for Fake {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        self.thread.take().unwrap().join().unwrap();
    }
}

fn setup(fake: &Fake, pagination: &str) -> TempDir {
    let project = tempfile::tempdir().unwrap();
    assert!(
        StdCommand::new("git")
            .args(["init", "-q"])
            .current_dir(project.path())
            .status()
            .unwrap()
            .success()
    );
    run(
        &project,
        &["init", "--layout", "single", "--environment", "dev"],
    );
    run(&project, &["install", "elasticsearch"]);
    run(
        &project,
        &["target", "add", "elasticsearch", "api", "--url", &fake.url],
    );
    std::fs::write(
        project
            .path()
            .join(".taku/applications/elasticsearch/version-9.yaml"),
        format!(
            r#"schema_version: 1
version: pagination-definition
application: {{ name: elasticsearch, version: ">=9.0.0, <10.0.0" }}
resource_types:
  widgets:
    - id: {{ pointer: /id, scope: universal }}
      display_name: {{ pointer: /name, strategy: name }}
      operations:
        read: {{ method: GET, path: "/widgets/{{id}}" }}
        list:
          method: GET
          path: /widgets
          cardinality: many
          extract: /items
          response: {{ collection: list }}
          pagination: {pagination}
        upsert: {{ method: PUT, path: "/widgets/{{id}}" }}
"#
        ),
    )
    .unwrap();
    project
}

fn output(project: &TempDir) -> std::process::Output {
    Command::cargo_bin("taku")
        .unwrap()
        .current_dir(project.path())
        .args(["--output", "json", "list", "--remote", "api", "widgets"])
        .output()
        .unwrap()
}

fn run(project: &TempDir, args: &[&str]) -> Value {
    let output = Command::cargo_bin("taku")
        .unwrap()
        .current_dir(project.path())
        .args(["--output", "json"])
        .args(args)
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    serde_json::from_slice(&output.stdout).unwrap()
}

#[test]
fn cursor_pagination_preserves_envelope_continuation_across_item_extraction() {
    let fake = Fake::start(false);
    let project = setup(&fake, CURSOR_PAGINATION);

    let listed: Value = serde_json::from_slice(&output(&project).stdout).unwrap();

    assert_eq!(listed["result"].as_array().unwrap().len(), 2);
    assert_eq!(listed["result"][0]["id"], "a");
    assert_eq!(listed["result"][1]["id"], "b");
}

#[test]
fn page_size_pagination_stops_at_a_short_page_with_positive_limits() {
    let fake = Fake::start(false);
    let project = setup(
        &fake,
        "{kind: page_size, page_parameter: page, size_parameter: size, size: 2, max_pages: 1}",
    );

    let listed: Value = serde_json::from_slice(&output(&project).stdout).unwrap();

    assert_eq!(listed["result"].as_array().unwrap().len(), 1);
    assert_eq!(listed["result"][0]["id"], "b");
    let requests = fake.requests.lock().unwrap();
    let pages: Vec<_> = requests.iter().filter(|url| *url != "/").collect();
    assert_eq!(pages, ["/widgets?page=1&size=2"]);
}

#[test]
fn page_size_pagination_rejects_zero_size() {
    assert_invalid_pagination(
        "{kind: page_size, page_parameter: page, size_parameter: size, size: 0, max_pages: 1}",
        "size",
    );
}

#[test]
fn page_size_pagination_rejects_zero_max_pages() {
    assert_invalid_pagination(
        "{kind: page_size, page_parameter: page, size_parameter: size, size: 2, max_pages: 0}",
        "max_pages",
    );
}

#[test]
fn cursor_pagination_rejects_zero_max_pages() {
    assert_invalid_pagination(
        "{kind: cursor, cursor_parameter: cursor, next_pointer: /next, max_pages: 0}",
        "max_pages",
    );
}

fn assert_invalid_pagination(pagination: &str, field: &str) {
    let fake = Fake::start(false);
    let project = setup(&fake, pagination);
    fake.requests.lock().unwrap().clear();

    let listed = output(&project);

    let stderr = String::from_utf8_lossy(&listed.stderr);
    assert!(!listed.status.success(), "accepted {pagination}");
    assert!(
        stderr.contains(&format!(
            "Resource Type widgets list pagination {field} must be positive"
        )),
        "{stderr}"
    );
    assert!(fake.requests.lock().unwrap().is_empty());
}

#[test]
fn pagination_rejects_duplicate_ids_across_pages() {
    let fake = Fake::start(true);
    let project = setup(&fake, CURSOR_PAGINATION);

    let listed = output(&project);

    assert!(!listed.status.success());
    assert!(String::from_utf8_lossy(&listed.stderr).contains("duplicate Resource ID"));
}

#[test]
fn list_reports_inbound_transformation_failures_in_its_output_envelope() {
    let fake = Fake::start_malformed();
    let project = setup(&fake, CURSOR_PAGINATION);

    let listed = output(&project);

    assert_eq!(listed.status.code(), Some(4));
    let report: Value = serde_json::from_slice(&listed.stdout).unwrap();
    assert_eq!(report["result"][0]["outcome"], "transformation_conflict");
}
