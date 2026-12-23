use super::{edit_catalog, run, setup};
use assert_cmd::Command;
use serde_json::{Value, json};
use std::path::Path;
use std::sync::{
    Arc, Mutex,
    atomic::{AtomicBool, Ordering},
};
use std::thread;
use std::time::Duration;
use tempfile::TempDir;
use tiny_http::{Header, Method, Response, Server};

struct Fake {
    url: String,
    bodies: Arc<Mutex<Vec<String>>>,
    content_types: Arc<Mutex<Vec<String>>>,
    urls: Arc<Mutex<Vec<String>>>,
    stop: Arc<AtomicBool>,
    thread: Option<thread::JoinHandle<()>>,
}

fn export_response(body: &str, extra_objects: &[Value]) -> String {
    let request: Value = serde_json::from_str(body).unwrap();
    let mut objects = vec![
        json!({"id":"9.4.2", "type":"config", "attributes":{}}),
        json!({"id":"9.4.2", "type":"config-global", "attributes":{}}),
        json!({"id":"obj-1", "type":"visualization", "attributes":{"title":"Chart","visState":"{\"a\":1}","yaml":"# keep\nx: 1\n"}}),
        json!({"attributes":{"color":"#48EFCF","description":"Elastic Stack Diagnostics (ESDiag)","name":"ESDiag"},"id":"5e05b9ee-3e49-4efd-8a16-94de208ebb83","references":[],"type":"tag"}),
    ];
    objects.extend_from_slice(extra_objects);
    if let Some(selected) = request.pointer("/objects/0") {
        objects.retain(|obj| obj["type"] == selected["type"] && obj["id"] == selected["id"]);
    } else {
        objects[2]["sort"] = json!([1]);
    }
    objects.push(json!({"exportedCount":objects.len(), "missingRefCount":0}));
    objects.iter().map(|value| format!("{value}\n")).collect()
}

impl Fake {
    fn start() -> Self {
        Self::with_saved_objects(Vec::new())
    }

    fn with_saved_objects(extra_objects: Vec<Value>) -> Self {
        let server = Server::http("127.0.0.1:0").unwrap();
        let url = format!("http://{}", server.server_addr());
        let bodies = Arc::new(Mutex::new(Vec::new()));
        let content_types = Arc::new(Mutex::new(Vec::new()));
        let urls = Arc::new(Mutex::new(Vec::new()));
        let stop = Arc::new(AtomicBool::new(false));
        let (captured, captured_content_types, captured_urls, ending) = (
            bodies.clone(),
            content_types.clone(),
            urls.clone(),
            stop.clone(),
        );
        let thread = thread::spawn(move || {
            while !ending.load(Ordering::Relaxed) {
                let Some(mut request) = server.recv_timeout(Duration::from_millis(50)).unwrap()
                else {
                    continue;
                };
                let mut body = String::new();
                request.as_reader().read_to_string(&mut body).unwrap();
                let content_type = request
                    .headers()
                    .iter()
                    .find(|header| header.field.equiv("content-type"))
                    .map(|header| header.value.as_str().to_owned())
                    .unwrap_or_default();
                captured.lock().unwrap().push(body.clone());
                captured_content_types.lock().unwrap().push(content_type);
                captured_urls.lock().unwrap().push(request.url().to_owned());
                let response = match (request.method(), request.url()) {
                    (&Method::Get, "/api/status") => {
                        Response::from_string(r#"{"version":{"number":"9.4.0"}}"#)
                    }
                    (
                        &Method::Post,
                        "/api/saved_objects/_export" | "/s/esdiag/api/saved_objects/_export",
                    ) => Response::from_string(export_response(&body, &extra_objects)).with_header(
                        Header::from_bytes("content-type", "application/x-ndjson").unwrap(),
                    ),
                    (&Method::Post, path)
                        if path.starts_with("/api/saved_objects/_import")
                            || path.starts_with("/s/esdiag/api/saved_objects/_import") =>
                    {
                        Response::from_string(r#"{"success":true}"#)
                    }
                    (&Method::Delete, "/s/esdiag/api/saved_objects/config/9.4.2") => {
                        Response::from_string("{}")
                    }
                    _ => Response::from_string("not found").with_status_code(404),
                };
                request.respond(response).unwrap();
            }
        });
        Self {
            url,
            bodies,
            content_types,
            urls,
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
#[test]
fn kibana_ndjson_is_unbundled_to_canonical_resources_and_rebuilt_only_for_push() {
    let fake = Fake::start();
    let project = setup(&fake.url);
    let listed = run(
        &project,
        &[
            "list",
            "--remote",
            "kb",
            "saved_objects",
            "--namespace",
            "esdiag",
            "visualization:obj-1",
        ],
    );
    assert_eq!(listed["result"][0]["id"], "visualization:obj-1");
    run(
        &project,
        &[
            "add",
            "kb",
            "saved_objects",
            "--namespace",
            "esdiag",
            "visualization:obj-1",
        ],
    );
    let path = project
        .path()
        .join("kb/esdiag/saved_objects/visualization/Chart-obj-1.toon");
    let canonical = read_canonical_export(&project, &path);
    run(
        &project,
        &[
            "fetch",
            "kb",
            "saved_objects",
            "--namespace",
            "esdiag",
            "visualization:obj-1",
        ],
    );
    edit_saved_objects(&project, &path, &canonical);
    run(
        &project,
        &[
            "push",
            "kb",
            "saved_objects",
            "--namespace",
            "esdiag",
            "--untracked",
            "allow",
            "--uncommitted",
            "allow",
        ],
    );
    assert_ndjson_import(&fake);
}

#[test]
fn long_data_view_titles_adopt_and_re_fetch_without_changing_their_paths() {
    let prefix = format!("logs-{}", "x".repeat(145));
    let shared = format!(
        "{prefix}-{}-*,metrics-{}-*",
        "y".repeat(75),
        "z".repeat(110)
    );
    let views = ["view-a", "view-b"].map(|id| {
        json!({
            "id": id, "type": "index-pattern",
            "attributes": {"title": format!("{shared},extra-{id}-*")}
        })
    });
    let fake = Fake::with_saved_objects(views.to_vec());
    let project = setup(&fake.url);
    let command = |command: &str, ids: &[&str]| {
        let mut args = vec![command, "kb", "saved_objects", "--namespace", "esdiag"];
        args.extend_from_slice(ids);
        run(&project, &args)["result"].as_array().unwrap().clone()
    };

    let ids = ["index-pattern:view-a", "index-pattern:view-b"];
    let added = command("add", &[ids[0], ids[1], "visualization:obj-1"]);
    assert_eq!(added.len(), 3);
    assert!(added.iter().all(|row| row["outcome"] == "added"));
    assert!(
        project
            .path()
            .join("kb/esdiag/saved_objects/visualization/Chart-obj-1.toon")
            .is_file()
    );

    let dir = project.path().join("kb/esdiag/saved_objects/index-pattern");
    let paths = [
        dir.join(format!("{prefix}-a51867d2.toon")),
        dir.join(format!("{prefix}-95eb7a08.toon")),
    ];
    let bytes = paths.each_ref().map(|path| std::fs::read(path).unwrap());
    for ((path, bytes), view) in paths.iter().zip(&bytes).zip(&views) {
        let local: Value = toon_format::decode_strict(std::str::from_utf8(bytes).unwrap()).unwrap();
        assert_eq!(local["id"], view["id"]);
        assert_eq!(local["attributes"]["title"], view["attributes"]["title"]);
        for component in [
            path.clone(),
            path.with_extension("delete.yaml"),
            path.with_extension("taku.tmp"),
        ] {
            assert!(component.file_name().unwrap().to_str().unwrap().len() <= 255);
        }
        assert!(!path.with_extension("taku.tmp").exists());
    }
    for _ in 0..2 {
        let fetched = command("fetch", &ids);
        assert_eq!(fetched.len(), 2);
        assert!(fetched.iter().all(|row| row["outcome"] == "observed"));
        let pulled = command("pull", &[ids[0], ids[1], "--yes"]);
        assert_eq!(pulled.len(), 2);
        assert!(pulled.iter().all(|row| row["outcome"] == "unchanged"));
    }
    assert_eq!(
        paths.each_ref().map(|path| std::fs::read(path).unwrap()),
        bytes
    );
    let removed = command("remove", &ids);
    assert_eq!(removed.len(), 2);
    for path in paths {
        assert!(!path.exists());
        assert!(path.with_extension("delete.yaml").is_file());
    }
}

fn assert_ndjson_import(fake: &Fake) {
    let bodies = fake.bodies.lock().unwrap();
    let import_index = bodies
        .iter()
        .position(|body| body.contains("\\\"a\\\":2"))
        .expect("NDJSON import body");
    let import = &bodies[import_index];
    assert!(
        fake.content_types.lock().unwrap()[import_index]
            .starts_with("multipart/form-data; boundary=")
    );
    assert!(import.contains(r#""id":"obj-1""#));
    assert!(import.contains(r#""type":"visualization""#));
    assert!(!import.contains("_taku"));
    assert!(!import.contains("visualization:obj-1"));
    assert!(import.contains("name=\"file\""));
    assert!(import.contains("filename=\"saved_objects.ndjson\""));
    assert!(
        fake.urls
            .lock()
            .unwrap()
            .iter()
            .any(|url| url == "/s/esdiag/api/saved_objects/_import?overwrite=true")
    );
    assert!(import.contains("\\\"a\\\":3"));
    assert_eq!(
        bodies
            .iter()
            .filter(|body| body.contains("\\\"a\\\":2") || body.contains("\\\"a\\\":3"))
            .count(),
        1
    );
    assert!(
        bodies
            .iter()
            .any(|body| body.contains("\"objects\"") && body.contains(r#""id":"obj-1""#))
    );
}

fn edit_saved_objects(project: &TempDir, path: &Path, canonical: &str) {
    let mut value: Value = toon_format::decode_strict(canonical).unwrap();
    value["attributes"]["visState"]["a"] = json!(2);
    std::fs::write(path, toon_format::encode_default(&value).unwrap()).unwrap();
    let second_path = project
        .path()
        .join("kb/esdiag/saved_objects/visualization/Second.json");
    let second = json!({
        "id": "obj-2",
        "type": "visualization",
        "attributes": {"title":"Second","visState":{"a":3},"yaml":"x: 2\n"}
    });
    std::fs::write(&second_path, serde_json::to_string_pretty(&second).unwrap()).unwrap();
    let cache_path = project
        .path()
        .join(".taku/cache/dev/kb/esdiag/saved_objects.yaml");
    let mut cache: serde_yaml::Value =
        serde_yaml::from_str(&std::fs::read_to_string(&cache_path).unwrap()).unwrap();
    cache["resources"]["visualization:obj-2"] = serde_yaml::to_value(json!({
        "local_hash":"different",
        "path":"kb/esdiag/saved_objects/visualization/Second.json",
        "present":true,
        "value":{
            "id":"obj-2",
            "type":"visualization",
            "attributes":{"title":"Second","visState":{"a":1},"yaml":"x: 2\n"}
        },
        "guard":"obj-2-guard"
    }))
    .unwrap();
    std::fs::write(&cache_path, serde_yaml::to_string(&cache).unwrap()).unwrap();
}

fn read_canonical_export(project: &TempDir, path: &Path) -> String {
    let canonical = std::fs::read_to_string(path).unwrap();
    assert!(
        !project
            .path()
            .join("kb/esdiag/saved_objects/Chart-obj-1.toon")
            .exists()
    );
    assert!(canonical.contains("visState:"));
    assert!(canonical.contains("# keep\\nx: 1"));
    let value: Value = toon_format::decode_strict(&canonical).unwrap();
    assert!(value.get("sort").is_none());
    assert!(
        !project
            .path()
            .join("kb/esdiag/saved_objects/export.ndjson")
            .exists()
    );
    canonical
}

#[test]
fn json_list_and_map_bundles_keep_their_declared_shape() {
    let fake = Fake::start();
    let project = setup(&fake.url);
    configure_bundle_inputs(&project);
    run(&project, &["fetch", "kb", "map_items"]);
    run(&project, &["fetch", "kb", "list_items"]);
    run(
        &project,
        &[
            "push",
            "kb",
            "map_items",
            "--missing",
            "restore",
            "--untracked",
            "allow",
            "--uncommitted",
            "allow",
        ],
    );
    run(
        &project,
        &[
            "push",
            "kb",
            "list_items",
            "--missing",
            "restore",
            "--untracked",
            "allow",
            "--uncommitted",
            "allow",
        ],
    );

    let bodies = fake.bodies.lock().unwrap();
    let body: Value = bodies
        .iter()
        .filter_map(|body| serde_json::from_str(body).ok())
        .find(|body: &Value| body.get("one").is_some())
        .unwrap();
    assert_eq!(
        body,
        json!({
            "one": {"name": "One", "value": 1},
            "two": {"name": "Two", "value": 2}
        })
    );
    let list: Value = bodies
        .iter()
        .filter_map(|body| serde_json::from_str(body).ok())
        .find(|body: &Value| body.is_array())
        .unwrap();
    assert_eq!(list, json!([{"id": "only", "name": "Only", "value": 1}]));
}

fn configure_bundle_inputs(project: &TempDir) {
    edit_catalog(project, |definition| {
        for (name, shape) in [("map_items", "map"), ("list_items", "list")] {
            definition["resource_types"][name] = serde_yaml::to_value(json!([{
                "id": {"pointer": "/id", "scope": "universal"},
                "display_name": {"pointer": "/name", "strategy": "name"},
                "write_intent": "upsert",
                "metadata": {"fields": ["/created_at"]},
                "operations": {
                    "read": {"method": "GET", "path": format!("/api/{name}/{{id}}"), "cardinality": "one"},
                    "upsert": {
                        "method": "POST",
                        "path": "/api/saved_objects/_import",
                        "cardinality": "many",
                        "bundle": {"shape": shape, "format": "json"}
                    }
                }
            }]))
            .unwrap();
        }
    });
    std::fs::create_dir_all(project.path().join("kb")).unwrap();
    std::fs::write(
        project.path().join("kb/.target.yaml"),
        "schema_version: 1\nmetadata: { track: true }\n",
    )
    .unwrap();
    let directory = project.path().join("kb/map_items");
    std::fs::create_dir_all(&directory).unwrap();
    std::fs::write(
        directory.join("Two.json"),
        serde_json::to_string_pretty(
            &json!({"id": "two", "name": "Two", "value": 2, "created_at": "server-owned"}),
        )
        .unwrap(),
    )
    .unwrap();
    std::fs::write(
        directory.join("One.json"),
        serde_json::to_string_pretty(
            &json!({"id": "one", "name": "One", "value": 1, "created_at": "server-owned"}),
        )
        .unwrap(),
    )
    .unwrap();
    let list_directory = project.path().join("kb/list_items");
    std::fs::create_dir_all(&list_directory).unwrap();
    std::fs::write(
        list_directory.join("Only.json"),
        serde_json::to_string_pretty(
            &json!({"id": "only", "name": "Only", "value": 1, "created_at": "server-owned"}),
        )
        .unwrap(),
    )
    .unwrap();
}

#[test]
fn saved_object_filenames_use_the_first_available_display_name_pointer() {
    let fake = Fake::start();
    let project = setup(&fake.url);

    run(
        &project,
        &[
            "add",
            "kb",
            "saved_objects",
            "--namespace",
            "esdiag",
            "tag:5e05b9ee-3e49-4efd-8a16-94de208ebb83",
        ],
    );

    assert!(
        project
            .path()
            .join("kb/esdiag/saved_objects/tag/ESDiag-208ebb83.toon")
            .is_file()
    );
}

#[test]
fn namespaced_resource_types_require_an_explicit_namespace_directory() {
    let project = setup("http://invalid");

    edit_catalog(&project, |definition| {
        definition["resource_types"]["saved_objects"][0]["namespaced"] =
            serde_yaml::Value::Bool(true);
    });

    write_namespace_examples(&project);

    let listed = run(&project, &["list"]);
    let resources = listed["result"].as_array().unwrap();
    assert_eq!(resources.len(), 3);
    for (namespace, id) in [
        ("esdiag", "dashboard-esdiag"),
        ("default", "dashboard-default"),
    ] {
        assert!(
            resources.iter().any(|resource| {
                resource["type"] == "saved_objects"
                    && resource["namespace"] == namespace
                    && resource["id"] == format!("dashboard:{id}")
            }),
            "missing saved object {id} in {namespace}"
        );
    }
    assert!(resources.iter().any(|resource| {
        resource["type"] == "spaces"
            && resource.get("namespace").is_none()
            && resource["id"] == "esdiag"
    }));
    assert!(
        !resources
            .iter()
            .any(|resource| resource["id"] == "unscoped")
    );

    let traversal = Command::cargo_bin("taku")
        .unwrap()
        .current_dir(project.path())
        .args(["list", "kb", "saved_objects", "--namespace", "../outside"])
        .output()
        .unwrap();
    assert!(!traversal.status.success());
    assert!(
        String::from_utf8_lossy(&traversal.stderr)
            .contains("Namespace must be one non-empty path segment")
    );
}

fn saved_object_directory(project: &TempDir, namespace: &str) -> std::path::PathBuf {
    let directory = project
        .path()
        .join("kb")
        .join(namespace)
        .join("saved_objects");
    std::fs::create_dir_all(&directory).unwrap();
    directory
}

fn reconcile_tracking_scopes(scopes: [(&str, &str); 2]) {
    let fake = Fake::with_saved_objects(vec![json!({
        "id":"shared", "type":"dashboard", "attributes":{"title":"Remote"}, "created_at":"synthetic"
    })]);
    let project = setup(&fake.url);
    edit_catalog(&project, |definition| {
        let types = &mut definition["resource_types"];
        types["saved_objects"][0]["metadata"] =
            serde_yaml::to_value(json!({"fields":["/created_at"]})).unwrap();
        // Same mock endpoint, independent Resource Type and directory policy.
        if scopes[0].1 != scopes[1].1 {
            types["other_objects"] = types["saved_objects"].clone();
        }
    });
    let directories = scopes.map(|(space, ty)| {
        let dir = project.path().join("kb").join(space).join(ty);
        std::fs::create_dir_all(dir.join("dashboard")).unwrap();
        std::fs::write(
            dir.join("dashboard/Shared.json"),
            r#"{"id":"shared","type":"dashboard","attributes":{"title":"Local"}}"#,
        )
        .unwrap();
        std::fs::write(
            dir.join(".resource.yaml"),
            "schema_version: 1\nmetadata: { track: true }\n",
        )
        .unwrap();
        dir
    });
    run(&project, &["fetch"]);
    run(&project, &["pull", "--yes"]);
    for dir in &directories {
        assert!(
            std::fs::read_to_string(dir.join("dashboard/Shared.json"))
                .unwrap()
                .contains("created_at")
        );
    }
    std::fs::write(
        directories[1].join(".resource.yaml"),
        "schema_version: 1\nmetadata: { track: false }\n",
    )
    .unwrap();
    run(&project, &["fetch"]);
    fake.urls.lock().unwrap().clear();
    let pulled = run(&project, &["pull", "--yes"]);
    assert_eq!(pulled["result"].as_array().unwrap().len(), 2);
    for (index, dir) in directories.iter().enumerate() {
        let text = std::fs::read_to_string(dir.join("dashboard/Shared.json")).unwrap();
        assert!(text.contains("Remote"));
        assert_eq!(text.contains("created_at"), index == 0, "{text}");
    }
    assert!(
        run(&project, &["diff"])["result"]
            .as_array()
            .unwrap()
            .is_empty()
    );
    assert!(fake.urls.lock().unwrap().is_empty());
}

#[test]
fn reconciliation_isolates_same_id_across_namespaces() {
    reconcile_tracking_scopes([("default", "saved_objects"), ("esdiag", "saved_objects")]);
}

#[test]
fn reconciliation_isolates_same_id_across_resource_types() {
    reconcile_tracking_scopes([("default", "saved_objects"), ("default", "other_objects")]);
}

fn write_namespace_examples(project: &TempDir) {
    for (namespace, id, title) in [
        ("esdiag", "dashboard-esdiag", "ESDiag Dashboard"),
        ("default", "dashboard-default", "Default Dashboard"),
    ] {
        let directory = saved_object_directory(project, namespace);
        std::fs::write(
            directory.join(format!("{title}.json")),
            serde_json::to_string_pretty(&json!({
                "id": id,
                "type": "dashboard",
                "attributes": {"title": title}
            }))
            .unwrap(),
        )
        .unwrap();
    }
    let obsolete = project.path().join("kb/saved_objects");
    std::fs::create_dir_all(&obsolete).unwrap();
    std::fs::write(
        obsolete.join("Unscoped.json"),
        r#"{"id":"unscoped","type":"dashboard","attributes":{"title":"Unscoped"}}"#,
    )
    .unwrap();
    let spaces = project.path().join("kb/spaces");
    std::fs::create_dir_all(&spaces).unwrap();
    std::fs::write(
        spaces.join("ESDiag.json"),
        r#"{"id":"esdiag","name":"ESDiag"}"#,
    )
    .unwrap();
}

#[test]
fn namespace_selectors_render_named_and_default_operation_paths() {
    let fake = Fake::start();
    let project = setup(&fake.url);

    let named = run(
        &project,
        &[
            "list",
            "--remote",
            "kb",
            "saved_objects",
            "--namespace",
            "esdiag",
            "visualization:obj-1",
        ],
    );
    assert_eq!(named["result"][0]["namespace"], "esdiag");
    assert_eq!(named["result"][0]["id"], "visualization:obj-1");

    let default = run(
        &project,
        &[
            "list",
            "--remote",
            "kb",
            "saved_objects",
            "--namespace",
            "default",
            "visualization:obj-1",
        ],
    );
    assert_eq!(default["result"][0]["namespace"], "default");
    assert_eq!(default["result"][0]["id"], "visualization:obj-1");

    let bodies = fake.bodies.lock().unwrap();
    assert_eq!(bodies.iter().filter(|body| !body.is_empty()).count(), 2);
    let urls = fake.urls.lock().unwrap();
    assert!(
        urls.iter()
            .any(|url| url == "/s/esdiag/api/saved_objects/_export")
    );
    assert!(urls.iter().any(|url| url == "/api/saved_objects/_export"));
}

#[test]
fn same_wire_id_across_types_is_observed_and_deleted_independently() {
    let fake = Fake::start();
    let project = setup(&fake.url);
    let command = |command: &str, rest: &[&str]| {
        let mut args = vec![command, "kb", "saved_objects", "--namespace", "esdiag"];
        args.extend_from_slice(rest);
        run(&project, &args)["result"].clone()
    };
    let remote = command("list", &["--remote"]);
    assert_eq!(remote.as_array().unwrap().len(), 4);
    assert_eq!(
        command("add", &["config:9.4.2", "config-global:9.4.2"])
            .as_array()
            .unwrap()
            .len(),
        2
    );
    command("fetch", &[]);
    let states = command("status", &[]);
    assert_eq!(states.as_array().unwrap().len(), 2);
    for object in states.as_array().unwrap() {
        assert_eq!(object["state"], "in_sync");
    }
    let path = project
        .path()
        .join(".taku/cache/dev/kb/esdiag/saved_objects.yaml");
    let cache: Value = serde_yaml::from_str(&std::fs::read_to_string(path).unwrap()).unwrap();
    for kind in ["config", "config-global"] {
        let id = format!("{kind}:9.4.2");
        let observed = &cache["resources"][&id]["value"];
        assert_eq!(observed["type"], kind);
        assert_eq!(observed["id"], "9.4.2");
        assert_eq!(observed["_taku"]["id"], id);
    }
    command("remove", &["config:9.4.2"]);
    command("fetch", &["config:9.4.2"]);
    let result = command(
        "push",
        &[
            "config:9.4.2",
            "--uncommitted",
            "allow",
            "--untracked",
            "allow",
        ],
    );
    assert_eq!(result[0]["outcome"], "deleted");
    assert!(
        fake.urls
            .lock()
            .unwrap()
            .iter()
            .any(|url| url == "/s/esdiag/api/saved_objects/config/9.4.2")
    );
    assert_eq!(command("list", &[])[0]["id"], "config-global:9.4.2");
}

#[test]
fn legacy_files_are_qualified_in_memory_and_inconsistent_ids_fail_closed() {
    let project = setup("http://invalid");
    let dir = saved_object_directory(&project, "default").join("dashboard");
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("Legacy.json");
    let legacy = r#"{"_taku":{"id":"a:b%20"},"id":"a:b%20","type":"dashboard"}"#;
    std::fs::write(&path, legacy).unwrap();
    let listed = run(&project, &["list", "kb", "saved_objects"]);
    assert_eq!(listed["result"][0]["id"], "dashboard:a%3Ab%2520");
    assert_eq!(std::fs::read_to_string(&path).unwrap(), legacy);
    for bad in [
        json!({"_taku":{"id":"config:1"},"id":"1","type":"tag"}),
        json!({"id":"1"}),
        json!({"id":"1","type":null}),
    ] {
        std::fs::write(&path, bad.to_string()).unwrap();
        Command::cargo_bin("taku")
            .unwrap()
            .current_dir(project.path())
            .args(["list", "kb", "saved_objects"])
            .assert()
            .failure();
    }
}

#[test]
fn stale_observations_cannot_supply_a_deletion_guard() {
    let fake = Fake::start();
    let project = setup(&fake.url);
    let args = [
        "kb",
        "saved_objects",
        "--namespace",
        "esdiag",
        "config:9.4.2",
    ];
    for command in ["add", "fetch"] {
        run(&project, &[&[command][..], &args].concat());
    }
    edit_catalog(&project, |definition| {
        definition["resource_types"]["saved_objects"][0]["display_name"]["strategy"] =
            "name".into();
    });
    let output = Command::cargo_bin("taku")
        .unwrap()
        .current_dir(project.path())
        .arg("remove")
        .args(args)
        .output()
        .unwrap();
    assert!(!output.status.success());
    assert!(String::from_utf8_lossy(&output.stderr).contains("taku fetch"));
    assert_eq!(
        run(&project, &["list", "kb", "saved_objects"])["result"][0]["id"],
        "config:9.4.2"
    );
}

#[test]
fn legacy_markers_use_wire_parameters_and_reject_missing_types() {
    let fake = Fake::start();
    let project = setup(&fake.url);
    let dir = saved_object_directory(&project, "esdiag");
    let path = dir.join("Config.delete.yaml");
    let mut marker = json!({
        "schema_version":1, "environment":"dev", "target":"kb", "namespace":"esdiag",
        "type":"saved_objects", "id":"9.4.2", "guard":"legacy-guard",
        "parameters":{"type":"config", "id":"9.4.2"},
        "source_path":"kb/esdiag/saved_objects/Config.json"
    });
    std::fs::write(&path, marker.to_string()).unwrap();
    let args = [
        "fetch",
        "kb",
        "saved_objects",
        "--namespace",
        "esdiag",
        "config:9.4.2",
    ];
    let report = run(&project, &args);
    assert_eq!(report["result"][0]["id"], "config:9.4.2");
    assert_eq!(report["result"][0]["outcome"], "observed");
    assert_eq!(std::fs::read_to_string(&path).unwrap(), marker.to_string());
    marker["parameters"] = json!({"id":"9.4.2"});
    std::fs::write(&path, marker.to_string()).unwrap();
    Command::cargo_bin("taku")
        .unwrap()
        .current_dir(project.path())
        .args(args)
        .assert()
        .failure();
}

#[test]
fn partial_fetch_does_not_rebind_legacy_keys_as_composite_observations() {
    let fake = Fake::start();
    let project = setup(&fake.url);
    let mut args = [
        "add",
        "kb",
        "saved_objects",
        "--namespace",
        "esdiag",
        "config:9.4.2",
    ];
    run(&project, &args);
    args[0] = "fetch";
    run(&project, &args);
    let path = project
        .path()
        .join(".taku/cache/dev/kb/esdiag/saved_objects.yaml");
    let mut cache: Value = serde_yaml::from_slice(&std::fs::read(&path).unwrap()).unwrap();
    cache.as_object_mut().unwrap().remove("identity_pointers");
    cache["resources"]["tag:legacy"] = cache["resources"]["config:9.4.2"].clone();
    std::fs::write(&path, serde_yaml::to_string(&cache).unwrap()).unwrap();
    run(&project, &args);
    let cache: Value = serde_yaml::from_slice(&std::fs::read(path).unwrap()).unwrap();
    assert_eq!(cache["identity_pointers"], json!(["/type", "/id"]));
    assert!(cache["resources"].get("tag:legacy").is_none());
}

#[test]
fn bulk_exports_omit_sort_and_match_per_object_reads() {
    let fake = Fake::start();
    let project = setup(&fake.url);
    let group = ["kb", "saved_objects", "--namespace", "esdiag"];
    let ids = ["visualization:obj-1", "config:9.4.2"];
    run(&project, &[&["add"][..], &group, &ids].concat());
    run(&project, &[&["fetch"][..], &group].concat());
    let path = project
        .path()
        .join(".taku/cache/dev/kb/esdiag/saved_objects.yaml");
    let cached = || {
        let file: Value = serde_yaml::from_slice(&std::fs::read(&path).unwrap()).unwrap();
        file["resources"][ids[0]].clone()
    };
    let bulk = cached();
    assert!(bulk["value"].get("sort").is_none());
    assert_eq!(bulk["value"]["attributes"]["visState"], json!({"a":1}));
    let exports = fake.bodies.lock().unwrap().clone();
    assert_eq!(
        exports
            .iter()
            .filter(|b| b.contains("\"type\":[\"*\"]"))
            .count(),
        2
    );
    assert!(!exports.iter().any(|b| b.contains("\"objects\"")));
    run(&project, &[&["fetch"][..], &group, &ids[..1]].concat());
    assert_eq!(bulk, cached());
}
