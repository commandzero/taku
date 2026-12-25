#![cfg(test)]

use assert_cmd::Command;
use serde_json::{Value, json};
use std::net::SocketAddr;
use std::process::Command as StdCommand;
use std::sync::{Arc, Mutex};
use std::thread;
use tempfile::TempDir;
use tiny_http::{Response, Server};

struct Api {
    url: String,
    requests: Arc<Mutex<Vec<(String, SocketAddr)>>>,
    server: Arc<Server>,
    worker: Option<thread::JoinHandle<()>>,
}

impl Api {
    fn start(reply: impl Fn(&str) -> Value + Send + Sync + 'static) -> Self {
        Self::with_status(move |path| (200, reply(path)))
    }

    fn with_status(reply: impl Fn(&str) -> (u16, Value) + Send + Sync + 'static) -> Self {
        let server = Arc::new(Server::http("127.0.0.1:0").unwrap());
        let url = format!("http://{}", server.server_addr());
        let requests = Arc::new(Mutex::new(Vec::new()));
        let (listener, log) = (server.clone(), requests.clone());
        let worker = thread::spawn(move || {
            thread::scope(|scope| {
                while let Ok(request) = listener.recv() {
                    let path = request.url().to_owned();
                    let peer = *request.remote_addr().unwrap();
                    log.lock().unwrap().push((path.clone(), peer));
                    let reply = &reply;
                    scope.spawn(move || {
                        let (status, body) = match path.as_str() {
                            "/" => (200, json!({"version":{"number":"9.4.3"}})),
                            _ => reply(&path),
                        };
                        request
                            .respond(
                                Response::from_string(body.to_string()).with_status_code(status),
                            )
                            .unwrap();
                    });
                }
            });
        });
        Self {
            url,
            requests,
            server,
            worker: Some(worker),
        }
    }

    fn paths(&self) -> Vec<String> {
        self.requests
            .lock()
            .unwrap()
            .iter()
            .map(|(path, _)| path.clone())
            .collect()
    }
}

impl Drop for Api {
    fn drop(&mut self) {
        self.server.unblock();
        self.worker.take().unwrap().join().unwrap();
    }
}

fn project_at(url: &str) -> TempDir {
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
        &["init", "--layout", "single", "--environment", "test"],
    );
    run(&project, &["install", "elasticsearch"]);
    run(
        &project,
        &["target", "add", "elasticsearch", "es", "--url", url],
    );
    project
}

fn run(project: &TempDir, args: &[&str]) -> Value {
    let output = output(project, args);
    assert!(
        output.status.success(),
        "taku {args:?} failed\nstdout: {}\nstderr: {}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    serde_json::from_slice(&output.stdout).unwrap()
}

fn output(project: &TempDir, args: &[&str]) -> std::process::Output {
    Command::cargo_bin("taku")
        .unwrap()
        .current_dir(project.path())
        .args(["--output", "json"])
        .args(args)
        .output()
        .unwrap()
}

#[test]
fn add_discovers_the_target_once_for_all_selected_ids() {
    let api = Api::start(|_| json!({"a":{"processors":[]},"b":{"processors":[]}}));
    let project = project_at(&api.url);
    let result = run(&project, &["add", "es", "ingest_pipelines", "b", "a"]);
    assert_eq!(result["result"][0]["id"], "a");
    assert_eq!(result["result"][1]["id"], "b");
    let paths = api.paths();
    assert_eq!(paths.iter().filter(|p| *p == "/").count(), 1);
    assert_eq!(
        paths.iter().filter(|p| *p == "/_ingest/pipeline").count(),
        1
    );
}

#[test]
fn discovery_and_list_reuse_one_http_connection() {
    let api = Api::start(|_| json!({"a":{"processors":[]}}));
    let project = project_at(&api.url);
    run(&project, &["list", "--remote", "es", "ingest_pipelines"]);
    let log = api.requests.lock().unwrap();
    assert_eq!(log.len(), 2);
    assert_eq!(log[0].1, log[1].1);
}

#[path = "cli_reads/filenames.rs"]
mod filenames;

#[path = "cli_reads/concurrency.rs"]
mod concurrency;

#[path = "cli_reads/hydration.rs"]
mod hydration;
