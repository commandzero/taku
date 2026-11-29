use super::{edit_catalog, run, setup};
use assert_cmd::Command;
use serde_json::{Value, json};
use std::sync::{
    Arc, Mutex,
    atomic::{AtomicBool, Ordering},
};
use std::thread;
use std::time::Duration;
use tempfile::TempDir;
use tiny_http::{Method, Response, Server};

struct UpsertFake {
    url: String,
    methods: Arc<Mutex<Vec<String>>>,
    stop: Arc<AtomicBool>,
    thread: Option<thread::JoinHandle<()>>,
}

struct OperationTransformFake {
    url: String,
    requests: Arc<Mutex<Vec<WorkflowRequest>>>,
    stop: Arc<AtomicBool>,
    thread: Option<thread::JoinHandle<()>>,
}

struct WorkflowRequest {
    route: String,
    body: String,
    if_match: Option<String>,
}

impl WorkflowRequest {
    fn json_body(&self) -> Value {
        serde_json::from_str(&self.body).unwrap()
    }
}

impl OperationTransformFake {
    fn start(create_status: u16) -> Self {
        let server = Server::http("127.0.0.1:0").unwrap();
        let url = format!("http://{}", server.server_addr());
        let requests = Arc::new(Mutex::new(Vec::new()));
        let stop = Arc::new(AtomicBool::new(false));
        let (captured, ending) = (requests.clone(), stop.clone());
        let thread = thread::spawn(move || {
            while !ending.load(Ordering::Relaxed) {
                let Some(mut request) = server.recv_timeout(Duration::from_millis(50)).unwrap()
                else {
                    continue;
                };
                let mut body = String::new();
                request.as_reader().read_to_string(&mut body).unwrap();
                let if_match = request
                    .headers()
                    .iter()
                    .find(|header| header.field.equiv("if-match"))
                    .map(|header| header.value.as_str().to_owned());
                captured.lock().unwrap().push(WorkflowRequest {
                    route: format!("{} {}", request.method(), request.url()),
                    body,
                    if_match,
                });
                let response = match (request.method(), request.url()) {
                    (&Method::Get, "/api/status") => {
                        Response::from_string(r#"{"version":{"number":"9.4.0"}}"#)
                    }
                    (
                        &Method::Get,
                        "/api/workflows/workflow/create-me" | "/api/workflows/workflow/z-create",
                    ) => Response::from_string("not found").with_status_code(404),
                    (&Method::Get, "/api/workflows/workflow/update-me") => Response::from_string(
                        r#"{"id":"update-me","name":"Old","enabled":false,"createdAt":"server-only","revision":"rev-update"}"#,
                    ),
                    (&Method::Get, "/api/workflows/workflow/z-update") => Response::from_string(
                        r#"{"id":"z-update","name":"Old","enabled":false,"revision":"rev-z"}"#,
                    ),
                    (&Method::Get, "/api/workflows?page=1&size=100") => Response::from_string(
                        r#"{"page":1,"size":100,"total":1,"results":[{"id":"listed","name":"Listed","enabled":true}]}"#,
                    ),
                    (&Method::Post, "/api/workflows/workflow") => {
                        Response::from_string(r#"{"ok":true}"#).with_status_code(create_status)
                    }
                    (
                        &Method::Put,
                        "/api/workflows/workflow/update-me" | "/api/workflows/bulk-update",
                    ) => Response::from_string(r#"{"ok":true}"#),
                    _ => Response::from_string("unexpected request").with_status_code(405),
                };
                request.respond(response).unwrap();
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

impl Drop for OperationTransformFake {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        self.thread.take().unwrap().join().unwrap();
    }
}

impl UpsertFake {
    fn start() -> Self {
        let server = Server::http("127.0.0.1:0").unwrap();
        let url = format!("http://{}", server.server_addr());
        let methods = Arc::new(Mutex::new(Vec::new()));
        let stop = Arc::new(AtomicBool::new(false));
        let (captured, ending) = (methods.clone(), stop.clone());
        let thread = thread::spawn(move || {
            while !ending.load(Ordering::Relaxed) {
                let Some(request) = server.recv_timeout(Duration::from_millis(50)).unwrap() else {
                    continue;
                };
                captured
                    .lock()
                    .unwrap()
                    .push(format!("{} {}", request.method(), request.url()));
                let response = match (request.method(), request.url()) {
                    (&Method::Get, "/api/status") => {
                        Response::from_string(r#"{"version":{"number":"9.4.0"}}"#)
                    }
                    (&Method::Get, "/api/spaces/space/new-space") => {
                        Response::from_string("not found").with_status_code(404)
                    }
                    (&Method::Post, "/api/spaces/space") => {
                        Response::from_string(r#"{"id":"new-space","name":"New Space"}"#)
                    }
                    _ => Response::from_string("unexpected request").with_status_code(405),
                };
                request.respond(response).unwrap();
            }
        });
        Self {
            url,
            methods,
            stop,
            thread: Some(thread),
        }
    }
}

impl Drop for UpsertFake {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        self.thread.take().unwrap().join().unwrap();
    }
}
#[test]
fn upsert_uses_create_when_a_resource_is_absent_and_no_native_upsert_exists() {
    let fake = UpsertFake::start();
    let project = setup(&fake.url);

    edit_catalog(&project, |definition| {
        definition["resource_types"]["spaces"][0]["operations"]
            .as_mapping_mut()
            .unwrap()
            .remove(serde_yaml::Value::String("upsert".into()));
    });

    let resources = project.path().join("kb/spaces");
    std::fs::create_dir_all(&resources).unwrap();
    std::fs::write(
        resources.join("New Space.json"),
        r#"{"id":"new-space","name":"New Space"}"#,
    )
    .unwrap();

    run(&project, &["fetch", "kb", "spaces", "new-space"]);
    let pushed = run(
        &project,
        &[
            "push",
            "kb",
            "spaces",
            "new-space",
            "--missing",
            "restore",
            "--uncommitted",
            "allow",
            "--untracked",
            "allow",
        ],
    );

    assert_eq!(pushed["result"][0]["outcome"], "success");
    let methods = fake.methods.lock().unwrap();
    assert!(methods.contains(&"POST /api/spaces/space".to_string()));
    assert!(!methods.iter().any(|request| request.starts_with("PUT ")));
}

#[test]
fn selected_write_operation_applies_its_own_outbound_transformations() {
    let fake = OperationTransformFake::start(200);
    let project = setup(&fake.url);

    configure_workflow_operations(&project);

    let listed = run(
        &project,
        &[
            "list",
            "--remote",
            "--namespace",
            "default",
            "kb",
            "workflows",
        ],
    );
    assert_eq!(listed["result"][0]["id"], "listed");

    let directory = project.path().join("kb/default/workflows");
    std::fs::create_dir_all(&directory).unwrap();
    std::fs::write(
        directory.join("Create.json"),
        r#"{"id":"create-me","name":"Create","enabled":true}"#,
    )
    .unwrap();
    std::fs::write(
        directory.join("Update.json"),
        r#"{"id":"update-me","name":"Update","enabled":true}"#,
    )
    .unwrap();

    run(&project, FETCH_WORKFLOWS);
    run(&project, PUSH_WORKFLOWS);

    let requests = fake.requests.lock().unwrap();
    let create = requests
        .iter()
        .find(|request| request.route == "POST /api/workflows/workflow")
        .map(WorkflowRequest::json_body)
        .unwrap();
    let update = requests
        .iter()
        .find(|request| request.route == "PUT /api/workflows/workflow/update-me")
        .map(WorkflowRequest::json_body)
        .unwrap();
    assert_eq!(create["id"], "create-me");
    assert!(update.get("id").is_none());
    assert_eq!(update["name"], "Update");
}

#[test]
fn upsert_batches_resources_by_the_selected_create_or_update_operation() {
    let fake = OperationTransformFake::start(200);
    let project = setup_workflow_batches(
        &fake.url,
        &["create-me", "update-me", "z-create", "z-update"],
    );
    run(&project, FETCH_WORKFLOWS);
    let pushed = run(&project, PUSH_WORKFLOWS);
    assert_eq!(pushed["result"].as_array().unwrap().len(), 4);

    let requests = fake.requests.lock().unwrap();
    let mut writes: Vec<_> = requests
        .iter()
        .filter(|request| !request.route.starts_with("GET "))
        .map(|request| (request.route.as_str(), request.json_body()))
        .collect();
    writes.sort_by_key(|(request, _)| *request);
    assert_eq!(
        writes,
        vec![
            (
                "POST /api/workflows/workflow",
                json!([
                    {"id": "create-me", "name": "create-me", "enabled": true},
                    {"id": "z-create", "name": "z-create", "enabled": true},
                ])
            ),
            (
                "PUT /api/workflows/bulk-update",
                json!({
                    "update-me": {"name": "update-me", "enabled": true},
                    "z-update": {"name": "z-update", "enabled": true},
                })
            ),
        ]
    );
}

#[test]
fn failed_fallback_create_batch_reports_creation_conflicts() {
    let fake = OperationTransformFake::start(503);
    let project = setup_workflow_batches(&fake.url, &["create-me", "update-me", "z-create"]);
    edit_catalog(&project, |definition| {
        definition["resource_types"]["workflows"][0]["operations"]["create"]["retry_safe"] =
            false.into();
    });
    run(&project, FETCH_WORKFLOWS);

    let pushed = Command::cargo_bin("taku")
        .unwrap()
        .current_dir(project.path())
        .args(["--output", "json"])
        .args(PUSH_WORKFLOWS)
        .assert()
        .code(4);
    let report: Value = serde_json::from_slice(&pushed.get_output().stdout).unwrap();
    let outcomes: std::collections::BTreeMap<_, _> = report["result"]
        .as_array()
        .unwrap()
        .iter()
        .map(|item| {
            (
                item["id"].as_str().unwrap(),
                item["outcome"].as_str().unwrap(),
            )
        })
        .collect();
    assert_eq!(
        outcomes,
        [
            ("create-me", "creation_conflict"),
            ("update-me", "success"),
            ("z-create", "creation_conflict"),
        ]
        .into()
    );
    assert_eq!(
        fake.requests
            .lock()
            .unwrap()
            .iter()
            .filter(|request| { request.route == "POST /api/workflows/workflow" })
            .count(),
        1
    );
}

#[test]
fn guarded_many_writes_keep_distinct_if_match_headers() {
    let fake = OperationTransformFake::start(200);
    let project = setup_workflow_batches(&fake.url, &["update-me", "z-update"]);
    edit_catalog(&project, |definition| {
        let workflows = &mut definition["resource_types"]["workflows"][0];
        workflows["concurrency_mode"] = "guarded".into();
        workflows["guard_pointer"] = "/revision".into();
        workflows["operations"]["update"]["guard_header"] = "if-match".into();
    });
    run(&project, FETCH_WORKFLOWS);
    run(&project, PUSH_WORKFLOWS);

    let requests = fake.requests.lock().unwrap();
    let mut updates: Vec<_> = requests
        .iter()
        .filter(|request| request.route == "PUT /api/workflows/bulk-update")
        .map(|request| (request.if_match.as_deref(), request.json_body()))
        .collect();
    updates.sort_by_key(|(guard, _)| *guard);
    assert_eq!(
        updates,
        [
            (
                Some("rev-update"),
                json!({"update-me": {"name": "update-me", "enabled": true}})
            ),
            (
                Some("rev-z"),
                json!({"z-update": {"name": "z-update", "enabled": true}})
            ),
        ]
    );
}

const FETCH_WORKFLOWS: &[&str] = &["fetch", "--namespace", "default", "kb", "workflows"];
const PUSH_WORKFLOWS: &[&str] = &[
    "push",
    "--namespace",
    "default",
    "kb",
    "workflows",
    "--missing",
    "restore",
    "--uncommitted",
    "allow",
    "--untracked",
    "allow",
];

fn setup_workflow_batches(url: &str, ids: &[&str]) -> TempDir {
    let project = setup(url);
    configure_workflow_operations(&project);
    configure_workflow_batches(&project);
    let directory = project.path().join("kb/default/workflows");
    std::fs::create_dir_all(&directory).unwrap();
    for id in ids {
        let resource = json!({"id": id, "name": id, "enabled": true});
        std::fs::write(directory.join(format!("{id}.json")), resource.to_string()).unwrap();
    }
    project
}

fn configure_workflow_batches(project: &TempDir) {
    edit_catalog(project, |definition| {
        let operations = &mut definition["resource_types"]["workflows"][0]["operations"];
        operations["create"]["cardinality"] = "many".into();
        operations["create"]["bundle"] =
            serde_yaml::from_str("{shape: list, format: json}").unwrap();
        operations["update"]["path"] = "/api/workflows/bulk-update".into();
        operations["update"]["cardinality"] = "many".into();
        operations["update"]["bundle"] =
            serde_yaml::from_str("{shape: map, format: json}").unwrap();
    });
}

fn configure_workflow_operations(project: &TempDir) {
    edit_catalog(project, |definition| {
        definition["resource_types"]["workflows"] = serde_yaml::to_value(json!([{
            "version": ">=9.4.0, <10.0.0",
            "id": {"pointer": "/id", "scope": "universal"},
            "display_name": {"pointer": "/name", "strategy": "name"},
            "namespaced": true,
            "write_intent": "upsert",
            "transformations": [{"kind": "remove", "pointer": "/createdAt"}],
            "operations": {
                "read": {
                    "method": "GET",
                    "path": "/api/workflows/workflow/{id}",
                    "namespace": {"prefix": "/s/{namespace}"},
                    "cardinality": "one"
                },
                "list": {
                    "method": "GET",
                    "path": "/api/workflows",
                    "namespace": {"prefix": "/s/{namespace}"},
                    "cardinality": "many",
                    "extract": "/results",
                    "response": {"collection": "list"},
                    "pagination": {
                        "kind": "page_size",
                        "page_parameter": "page",
                        "size_parameter": "size",
                        "size": 100,
                        "max_pages": 2
                    }
                },
                "create": {
                    "method": "POST",
                    "path": "/api/workflows/workflow",
                    "namespace": {"prefix": "/s/{namespace}"},
                    "cardinality": "one"
                },
                "update": {
                    "method": "PUT",
                    "path": "/api/workflows/workflow/{id}",
                    "namespace": {"prefix": "/s/{namespace}"},
                    "cardinality": "one",
                    "transformations": [{"kind": "omit", "pointer": "/id"}]
                }
            }
        }]))
        .unwrap();
    });
}
