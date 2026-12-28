#![cfg(test)]

use assert_cmd::Command;
use resource_control::{CompletionIntent, CompletionQuery, completion_candidates};
use serde_json::{Value, json};
use std::process::Command as StdCommand;
use tempfile::TempDir;

#[path = "cli_sync/fake.rs"]
mod fake;
#[path = "cli_sync/migration.rs"]
mod migration;

#[path = "cli_sync/deletion.rs"]
mod deletion;

#[path = "cli_sync/sanitization.rs"]
mod sanitization;

use fake::FakeTarget;

fn project_with_neighbor(target: &FakeTarget) -> TempDir {
    let project = setup(target);
    run(
        &project,
        &[
            "target",
            "add",
            "elasticsearch",
            "neighbor",
            "--url",
            &target.url,
        ],
    );
    std::fs::create_dir_all(project.path().join("neighbor")).unwrap();
    project
}

#[test]
fn placement_scoped_add_ignores_unrelated_bad_hint_but_validate_rejects_it() {
    let target = FakeTarget::start();
    let project = project_with_neighbor(&target);
    let hint = project.path().join("neighbor/.target.yaml");
    std::fs::write(&hint, "schema_version: 1\nunknown_field: true\n").unwrap();
    for args in [
        &["validate"][..],
        &["fetch", "neighbor", "ingest_pipelines"],
        &["add", "neighbor", "ingest_pipelines", "pipe-2"],
    ] {
        let failed = output(&project, args);
        let stderr = String::from_utf8_lossy(&failed.stderr);
        assert!(
            !failed.status.success() && stderr.contains("invalid .target.yaml"),
            "{stderr}"
        );
    }
    assert!(target.requests.lock().unwrap().is_empty());
    assert!(
        !project
            .path()
            .join(".taku/baselines/dev/neighbor.yaml")
            .exists()
    );
    assert_eq!(
        std::fs::read_dir(hint.parent().unwrap()).unwrap().count(),
        1
    );

    let directory = project.path().join("es/ingest_pipelines");
    let existing = directory.join("Pipeline.json");
    let before = std::fs::read(&existing).unwrap();
    let add = ["add", "es", "ingest_pipelines", "pipe-2"];
    run(&project, &add);
    let adopted = directory.join("Second-pipe-2.toon");
    let bytes = std::fs::read(&adopted).unwrap();
    let duplicate = output(&project, &add);
    assert!(!duplicate.status.success());
    assert!(String::from_utf8_lossy(&duplicate.stderr).contains("already managed"));
    assert_eq!(std::fs::read(existing).unwrap(), before);
    assert_eq!(std::fs::read(adopted).unwrap(), bytes);
    assert_eq!(std::fs::read_dir(directory).unwrap().count(), 2);
    assert!(
        target
            .requests
            .lock()
            .unwrap()
            .iter()
            .all(|r| r.method == "GET")
    );
}

#[cfg(unix)]
#[test]
fn placement_symlinked_target_root_blocks_adoption_before_requests() {
    let target = FakeTarget::start();
    let project = setup(&target);
    let outside = tempfile::tempdir().unwrap();
    let root = project.path().join("es");
    std::fs::rename(&root, outside.path().join("original")).unwrap();
    std::os::unix::fs::symlink(outside.path(), &root).unwrap();
    for args in [
        &["validate"][..],
        &["add", "es", "ingest_pipelines", "pipe-2"],
    ] {
        let failed = output(&project, args);
        let stderr = String::from_utf8_lossy(&failed.stderr);
        assert!(
            !failed.status.success() && stderr.contains("symlink"),
            "{stderr}"
        );
    }
    assert!(target.requests.lock().unwrap().is_empty());
    assert!(root.is_symlink());
    assert_eq!(std::fs::read_dir(outside.path()).unwrap().count(), 1);
    assert!(!project.path().join(".taku/baselines/dev/es.yaml").exists());
}

#[cfg(unix)]
#[test]
fn placement_unreadable_subtree_only_blocks_its_target_and_full_validation() {
    use std::os::unix::fs::PermissionsExt;
    let target = FakeTarget::start();
    let project = project_with_neighbor(&target);
    let dir = project.path().join("neighbor/private");
    std::fs::create_dir(&dir).unwrap();
    let original = std::fs::metadata(&dir).unwrap().permissions();
    std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o000)).unwrap();
    // Privileged runners can bypass mode bits. Restore permissions before any assertions.
    let denied =
        std::fs::read_dir(&dir).is_err_and(|e| e.kind() == std::io::ErrorKind::PermissionDenied);
    let validation = output(&project, &["validate"]);
    let selected = output(&project, &["fetch", "neighbor", "ingest_pipelines"]);
    let before = target.requests.lock().unwrap().len();
    let unrelated = output(&project, &["fetch", "es", "ingest_pipelines"]);
    std::fs::set_permissions(&dir, original).unwrap();
    if denied {
        assert!(!validation.status.success());
        assert!(!selected.status.success());
        assert_eq!(before, 0);
    }
    assert!(
        unrelated.status.success(),
        "{}",
        String::from_utf8_lossy(&unrelated.stderr)
    );
    assert!(target.requests.lock().unwrap().len() > before);
}

#[test]
fn changed_application_version_that_selects_a_new_definition_blocks_push_until_pull_reconciles() {
    let target = FakeTarget::start();
    let project = setup(&target);
    let definition = r#"schema_version: 1
version: "variant-definition"
application: { name: elasticsearch, version: ">=9.0.0, <10.0.0" }
resource_types:
  ingest_pipelines:
    - version: ">=9.0.0, <9.2.0"
      id: { pointer: /id, scope: universal }
      display_name: { pointer: /name, strategy: name }
      operations:
        read: { method: GET, path: "/_ingest/pipeline/{id}", extract: "/{id}" }
        upsert: { method: PUT, path: "/_ingest/pipeline/{id}" }
    - version: ">=9.2.0, <10.0.0"
      id: { pointer: /id, scope: universal }
      display_name: { pointer: /name, strategy: name }
      operations:
        read: { method: GET, path: "/_ingest/pipeline/{id}", extract: "/{id}" }
        upsert: { method: PUT, path: "/_ingest/pipeline/{id}" }
"#;
    std::fs::write(
        project
            .path()
            .join(".taku/applications/elasticsearch/version-9.yaml"),
        definition,
    )
    .unwrap();
    run(&project, &["fetch"]);
    assert!(
        std::fs::read_to_string(project.path().join(".taku/baselines/dev/es.yaml"))
            .unwrap()
            .contains(">=9.0.0, <9.2.0")
    );
    *target.version.lock().unwrap() = "9.2.0".into();
    let desired = project.path().join("es/ingest_pipelines/Pipeline.json");
    let mut local: Value =
        serde_json::from_str(&std::fs::read_to_string(&desired).unwrap()).unwrap();
    local["description"] = json!("local-v2");
    std::fs::write(&desired, serde_json::to_string_pretty(&local).unwrap()).unwrap();
    let blocked = output(
        &project,
        &["push", "--untracked", "allow", "--uncommitted", "allow"],
    );
    assert!(!blocked.status.success());
    assert!(
        String::from_utf8_lossy(&blocked.stderr).contains("different Resource Type Definitions")
    );
    run(&project, &["fetch"]);
    run(&project, &["pull", "--yes"]);
    assert!(
        std::fs::read_to_string(project.path().join(".taku/baselines/dev/es.yaml"))
            .unwrap()
            .contains(">=9.2.0, <10.0.0")
    );
}

#[test]
fn target_scoped_pending_create_becomes_identified_only_after_trustworthy_success() {
    let target = FakeTarget::start();
    let project = setup(&target);
    let definition = r#"schema_version: 1
version: "test-definition"
application: { name: elasticsearch, version: ">=9.0.0, <10.0.0" }
resource_types:
  jobs:
    - id: { pointer: /id, scope: target }
      display_name: { pointer: /name, strategy: name }
      write_intent: create
      operations:
        read: { method: GET, path: "/jobs/{id}" }
        create: { method: POST, path: "/jobs", response: resource }
"#;
    std::fs::write(
        project
            .path()
            .join(".taku/applications/elasticsearch/version-9.yaml"),
        definition,
    )
    .unwrap();
    let dir = project.path().join("es/jobs");
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("Pending Job.json");
    std::fs::write(&path, "{ name: 'Pending Job', enabled: true }").unwrap();
    run(&project, &["fetch", "es", "jobs"]);
    let result = run(
        &project,
        &[
            "push",
            "es",
            "jobs",
            "--untracked",
            "allow",
            "--uncommitted",
            "allow",
        ],
    );
    assert_eq!(result["result"][0]["outcome"], "success");
    let created: Value = serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap();
    assert_eq!(created["id"], "job-1");
    let observation: Value = serde_yaml::from_str(
        &std::fs::read_to_string(project.path().join(".taku/cache/dev/es/jobs.yaml")).unwrap(),
    )
    .unwrap();
    let resources = observation["resources"].as_object().unwrap();
    assert_eq!(resources.len(), 1);
    assert_eq!(resources["job-1"]["present"], true);
    assert_eq!(resources["job-1"]["value"], created);
    assert_eq!(resources["job-1"]["local_value"], created);
    assert_eq!(
        target
            .requests
            .lock()
            .unwrap()
            .iter()
            .filter(|r| r.method == "POST" && r.path == "/jobs")
            .count(),
        1
    );
    drop(target);
    let status = run(&project, &["status", "es", "jobs"]);
    assert_eq!(status["result"][0]["id"], "job-1");
    assert_eq!(status["result"][0]["state"], "in_sync");
}

const MAPPED_JOB_DEFINITION: &str = r#"schema_version: 1
version: "test-definition"
application: { name: elasticsearch, version: ">=9.0.0, <10.0.0" }
resource_types:
  jobs:
    - id: { pointer: /id, scope: target }
      display_name: { pointer: /name, strategy: name }
      write_intent: create
      operations:
        read: { method: GET, path: "/mapped-jobs/{id}" }
        create:
          method: POST
          path: /mapped-jobs
          response:
            identity_pointer: /assigned_id
            resource_pointer: /resource
"#;

#[test]
fn mapped_mutation_response_becomes_authoritative_observed_state() {
    let target = FakeTarget::start();
    let project = setup(&target);
    std::fs::write(
        project
            .path()
            .join(".taku/applications/elasticsearch/version-9.yaml"),
        MAPPED_JOB_DEFINITION,
    )
    .unwrap();
    let dir = project.path().join("es/jobs");
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("Pending Job.json");
    let desired = json!({"_taku": {"id": "job-1"}, "name": "Pending Job", "enabled": true});
    std::fs::write(&path, serde_json::to_string_pretty(&desired).unwrap()).unwrap();
    run(&project, &["fetch", "es", "jobs"]);
    target.requests.lock().unwrap().clear();

    let result = run(
        &project,
        &[
            "push",
            "es",
            "jobs",
            "--untracked",
            "allow",
            "--uncommitted",
            "allow",
        ],
    );

    assert_eq!(result["result"][0]["outcome"], "success");
    let expected = json!({
        "_taku": {"id": "job-1"},
        "name": "Pending Job",
        "enabled": false
    });
    let created: Value = serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap();
    assert_eq!(created, desired);
    let observation: Value = serde_yaml::from_str(
        &std::fs::read_to_string(project.path().join(".taku/cache/dev/es/jobs.yaml")).unwrap(),
    )
    .unwrap();
    assert_eq!(observation["resources"]["job-1"]["present"], true);
    assert_eq!(observation["resources"]["job-1"]["value"], expected);
    let status = run(&project, &["status", "es", "jobs"]);
    assert_eq!(status["result"][0]["state"], "drift");

    let requests = target.requests.lock().unwrap();
    let mutations: Vec<_> = requests.iter().filter(|r| r.method == "POST").collect();
    assert_eq!(mutations.len(), 1);
    assert_eq!(mutations[0].path, "/mapped-jobs");
    assert_eq!(
        serde_json::from_str::<Value>(&mutations[0].body).unwrap(),
        json!({"id": "job-1", "name": "Pending Job", "enabled": true})
    );
    assert_eq!(requests.last().unwrap().method, "POST");
}

#[test]
fn status_only_push_invalidates_cached_resource() {
    let target = FakeTarget::start();
    let project = setup(&target);
    run(&project, &["fetch"]);
    assert_eq!(run(&project, &["status"])["result"][0]["state"], "drift");

    let result = run(
        &project,
        &["push", "--untracked", "allow", "--uncommitted", "allow"],
    );
    assert_eq!(result["result"][0]["outcome"], "success");
    drop(target);

    let status = output(&project, &["status"]);
    assert!(!status.status.success());
    assert!(String::from_utf8_lossy(&status.stderr).contains("absent from Observed State"));
}

#[test]
fn provider_precedence_and_dotenv_validation_do_not_expose_credentials() {
    let target = FakeTarget::start();
    let project = setup(&target);
    std::fs::write(
        project.path().join("credentials.env"),
        b"\xef\xbb\xbfTOKEN=\"Bearer FILE-SENTINEL\"\n",
    )
    .unwrap();
    let process = Command::cargo_bin("taku")
        .unwrap()
        .current_dir(project.path())
        .env("TOKEN", "Bearer PROCESS-SENTINEL")
        .args(["--output", "json", "fetch"])
        .output()
        .unwrap();
    assert!(
        process.status.success(),
        "{}",
        String::from_utf8_lossy(&process.stderr)
    );
    assert!(!String::from_utf8_lossy(&process.stdout).contains("PROCESS-SENTINEL"));
    assert_eq!(
        target
            .requests
            .lock()
            .unwrap()
            .last()
            .unwrap()
            .authorization
            .as_deref(),
        Some("Bearer PROCESS-SENTINEL")
    );
    let cli = Command::cargo_bin("taku")
        .unwrap()
        .current_dir(project.path())
        .args([
            "--output",
            "json",
            "fetch",
            "--set",
            "authorization=Bearer CLI-SENTINEL",
        ])
        .output()
        .unwrap();
    assert!(cli.status.success());
    assert_eq!(
        target
            .requests
            .lock()
            .unwrap()
            .last()
            .unwrap()
            .authorization
            .as_deref(),
        Some("Bearer CLI-SENTINEL")
    );
    std::fs::write(
        project.path().join("credentials.env"),
        "TOKEN=FIRST-SECRET\nTOKEN=SECOND-SECRET\n",
    )
    .unwrap();
    let duplicate = output(&project, &["fetch"]);
    assert!(!duplicate.status.success());
    let error = String::from_utf8_lossy(&duplicate.stderr);
    assert!(error.contains("duplicate key TOKEN"));
    assert!(!error.contains("FIRST-SECRET"));
    assert!(!error.contains("SECOND-SECRET"));
}

#[test]
fn remote_list_add_remove_and_forget_preserve_partial_inventory_safety() {
    let target = FakeTarget::start();
    let project = setup(&target);
    run(&project, &["fetch"]);

    let remote = run(
        &project,
        &["list", "--remote", "--untracked", "es", "ingest_pipelines"],
    );
    assert_eq!(remote["result"].as_array().unwrap().len(), 1);
    assert_eq!(remote["result"][0]["id"], "pipe-2");
    run(&project, &["add", "es", "ingest_pipelines", "pipe-2"]);
    assert!(
        project
            .path()
            .join("es/ingest_pipelines/Second-pipe-2.toon")
            .is_file()
    );

    let request_count = target.requests.lock().unwrap().len();
    run(&project, &["remove", "es", "ingest_pipelines", "pipe-1"]);
    assert_eq!(target.requests.lock().unwrap().len(), request_count);
    let markers: Vec<_> = std::fs::read_dir(project.path().join("es/ingest_pipelines"))
        .unwrap()
        .filter_map(Result::ok)
        .filter(|e| e.file_name().to_string_lossy().ends_with(".delete.yaml"))
        .collect();
    assert_eq!(markers.len(), 1);
    assert!(
        !project
            .path()
            .join("es/ingest_pipelines/Pipeline.json")
            .exists()
    );
    run(&project, &["forget", "es", "ingest_pipelines", "pipe-1"]);
    assert!(!markers[0].path().exists());
    assert_eq!(target.requests.lock().unwrap().len(), request_count);
}

#[test]
fn remote_completion_lists_untracked_ids_without_persisting_operational_state() {
    let target = FakeTarget::start();
    let project = setup(&target);
    let definition_path = project
        .path()
        .join(".taku/applications/elasticsearch/version-9.yaml");
    let mut definition: serde_yaml::Value =
        serde_yaml::from_str(&std::fs::read_to_string(&definition_path).unwrap()).unwrap();
    let mut non_many = definition["resource_types"]["ingest_pipelines"][0].clone();
    non_many["operations"]["list"]["hydrates"] = false.into();
    non_many["operations"]["list"]["cardinality"] = serde_yaml::Value::String("one".into());
    non_many["operations"]["list"]["response"] = serde_yaml::Value::Null;
    definition["resource_types"]["single_list"] = serde_yaml::Value::Sequence(vec![non_many]);
    std::fs::write(
        &definition_path,
        serde_yaml::to_string(&definition).unwrap(),
    )
    .unwrap();
    let mut types = CompletionQuery::new(project.path(), CompletionIntent::RemoteResourceType);
    types.target = Some("es".into());
    let types = completion_candidates(&types).unwrap();
    assert!(
        types
            .iter()
            .any(|candidate| candidate.value == "ingest_pipelines")
    );
    assert!(
        types
            .iter()
            .all(|candidate| candidate.value != "single_list")
    );
    let mut query = CompletionQuery::new(
        project.path(),
        CompletionIntent::RemoteResourceId {
            untracked_only: true,
        },
    );
    query.target = Some("es".into());
    query.resource_type = Some("ingest_pipelines".into());

    let candidates = completion_candidates(&query).unwrap();

    assert_eq!(
        candidates
            .iter()
            .map(|candidate| candidate.value.as_str())
            .collect::<Vec<_>>(),
        ["pipe-2"]
    );
    query.intent = CompletionIntent::RemoteResourceId {
        untracked_only: false,
    };
    assert_eq!(
        completion_candidates(&query)
            .unwrap()
            .iter()
            .map(|candidate| candidate.value.as_str())
            .collect::<Vec<_>>(),
        ["pipe-1", "pipe-2"]
    );
    assert!(!project.path().join(".taku/baselines").exists());
    assert!(!project.path().join(".taku/cache/dev").exists());
}

const GUARDED_PIPELINE_DEFINITION: &str = r#"schema_version: 1
version: guard-definition
application: { name: elasticsearch, version: ">=9.0.0, <10.0.0" }
resource_types:
  ingest_pipelines:
    - id: { pointer: /id, scope: universal }
      display_name: { pointer: /name, strategy: name }
      concurrency_mode: guarded
      guard_pointer: /version
      transformations: [{ kind: remove, pointer: /version }]
      operations:
        read: { method: GET, path: "/_ingest/pipeline/{id}", extract: "/{id}" }
        upsert: { method: PUT, path: "/_ingest/pipeline/{id}", guard_header: if-match }
"#;

#[test]
fn guarded_concurrency_uses_a_response_token_without_persisting_the_response_only_field() {
    let target = FakeTarget::start();
    let project = setup(&target);
    std::fs::write(
        project
            .path()
            .join(".taku/applications/elasticsearch/version-9.yaml"),
        GUARDED_PIPELINE_DEFINITION,
    )
    .unwrap();
    run(&project, &["fetch"]);
    let cache = std::fs::read_to_string(
        project
            .path()
            .join(".taku/cache/dev/es/ingest_pipelines.yaml"),
    )
    .unwrap();
    assert!(!cache.lines().any(|line| matches!(
        line.trim(),
        "version: '7'" | "version: \"7\"" | "version: 7"
    )));
    assert!(
        cache.contains("guard: '7'")
            || cache.contains("guard: \"7\"")
            || cache.contains("guard: 7")
    );
    let path = project.path().join("es/ingest_pipelines/Pipeline.json");
    let mut value: Value = serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
    value["description"] = json!("guarded");
    std::fs::write(path, serde_json::to_string_pretty(&value).unwrap()).unwrap();
    target.requests.lock().unwrap().clear();
    let planned = run(
        &project,
        &[
            "push",
            "--dry-run",
            "--untracked",
            "allow",
            "--uncommitted",
            "allow",
        ],
    );
    assert_eq!(planned["result"][0]["outcome"], "planned");
    assert_eq!(
        target
            .requests
            .lock()
            .unwrap()
            .iter()
            .filter(|request| request.method == "GET" && request.path == "/_ingest/pipeline/pipe-1")
            .count(),
        1
    );
    assert!(
        !target
            .requests
            .lock()
            .unwrap()
            .iter()
            .any(|request| request.method == "PUT")
    );
    target.requests.lock().unwrap().clear();
    run(
        &project,
        &["push", "--untracked", "allow", "--uncommitted", "allow"],
    );
    assert_eq!(
        target
            .requests
            .lock()
            .unwrap()
            .iter()
            .find(|request| request.method == "PUT")
            .unwrap()
            .if_match
            .as_deref(),
        Some("7")
    );
}

#[test]
fn create_only_dry_run_rechecks_remote_absence_instead_of_trusting_the_cache() {
    let target = FakeTarget::start();
    let project = setup(&target);
    let definition_path = project
        .path()
        .join(".taku/applications/elasticsearch/version-9.yaml");
    let mut definition: serde_yaml::Value =
        serde_yaml::from_str(&std::fs::read_to_string(&definition_path).unwrap()).unwrap();
    definition["resource_types"]["ingest_pipelines"][0]["write_intent"] =
        serde_yaml::Value::String("create".into());
    std::fs::write(
        &definition_path,
        serde_yaml::to_string(&definition).unwrap(),
    )
    .unwrap();
    run(&project, &["fetch"]);
    let cache_path = project
        .path()
        .join(".taku/cache/dev/es/ingest_pipelines.yaml");
    let mut cache: serde_yaml::Value =
        serde_yaml::from_str(&std::fs::read_to_string(&cache_path).unwrap()).unwrap();
    cache["resources"]["pipe-1"]["present"] = serde_yaml::Value::Bool(false);
    cache["resources"]["pipe-1"]["value"] = serde_yaml::Value::Null;
    std::fs::write(&cache_path, serde_yaml::to_string(&cache).unwrap()).unwrap();
    target.requests.lock().unwrap().clear();

    let failed = output(
        &project,
        &[
            "push",
            "--dry-run",
            "--untracked",
            "allow",
            "--uncommitted",
            "allow",
        ],
    );

    assert!(!failed.status.success());
    let report: Value = serde_json::from_slice(&failed.stdout).unwrap();
    assert_eq!(report["result"][0]["outcome"], "creation_conflict");
    assert_eq!(
        target
            .requests
            .lock()
            .unwrap()
            .iter()
            .filter(|request| request.method == "GET" && request.path == "/_ingest/pipeline/pipe-1")
            .count(),
        1
    );
}

#[test]
fn fetch_reports_inbound_transformation_failures_as_structured_conflicts() {
    let target = FakeTarget::start();
    let project = setup(&target);
    let definition_path = project
        .path()
        .join(".taku/applications/elasticsearch/version-9.yaml");
    let mut definition: serde_yaml::Value =
        serde_yaml::from_str(&std::fs::read_to_string(&definition_path).unwrap()).unwrap();
    definition["resource_types"]["ingest_pipelines"][0]["transformations"] =
        serde_yaml::from_str("- { kind: extract, pointer: /missing }\n").unwrap();
    std::fs::write(
        &definition_path,
        serde_yaml::to_string(&definition).unwrap(),
    )
    .unwrap();

    let fetched = output(&project, &["fetch"]);

    assert_eq!(fetched.status.code(), Some(4));
    let report: Value = serde_json::from_slice(&fetched.stdout).unwrap();
    assert_eq!(report["result"][0]["outcome"], "transformation_conflict");
}

#[test]
fn patch_mutation_mode_compares_and_pulls_only_fields_owned_by_the_resource() {
    let target = FakeTarget::start();
    let project = setup(&target);
    let definition_path = project
        .path()
        .join(".taku/applications/elasticsearch/version-9.yaml");
    let mut definition: serde_yaml::Value =
        serde_yaml::from_str(&std::fs::read_to_string(&definition_path).unwrap()).unwrap();
    definition["resource_types"]["ingest_pipelines"][0]["mutation_mode"] =
        serde_yaml::Value::String("patch".into());
    std::fs::write(
        &definition_path,
        serde_yaml::to_string(&definition).unwrap(),
    )
    .unwrap();
    let desired_path = project.path().join("es/ingest_pipelines/Pipeline.json");
    std::fs::write(
        &desired_path,
        serde_json::to_string_pretty(&json!({"id":"pipe-1","name":"Pipeline","processors":[]}))
            .unwrap(),
    )
    .unwrap();

    run(&project, &["fetch"]);
    let status = run(&project, &["status"]);
    assert_eq!(status["result"][0]["state"], "in_sync");
    let mut local: Value =
        serde_json::from_str(&std::fs::read_to_string(&desired_path).unwrap()).unwrap();
    local["enabled"] = json!(true);
    std::fs::write(&desired_path, serde_json::to_string_pretty(&local).unwrap()).unwrap();
    let pulled = run(&project, &["pull", "--yes"]);
    assert_eq!(pulled["result"][0]["outcome"], "local_only");

    let desired: Value =
        serde_json::from_str(&std::fs::read_to_string(desired_path).unwrap()).unwrap();
    assert!(desired.get("description").is_none());
    assert!(desired.get("version").is_none());
    assert_eq!(desired["enabled"], true);
}

#[test]
fn diff_rejects_observed_state_bound_to_different_project_inputs() {
    let target = FakeTarget::start();
    let project = setup(&target);
    run(&project, &["fetch"]);
    let project_file = project.path().join(".taku/project.yaml");
    let mut config: serde_yaml::Value =
        serde_yaml::from_str(&std::fs::read_to_string(&project_file).unwrap()).unwrap();
    config["environments"]["dev"]["targets"]["es"]["headers"] =
        serde_yaml::from_str("x-changed: yes\n").unwrap();
    std::fs::write(&project_file, serde_yaml::to_string(&config).unwrap()).unwrap();

    let failed = output(&project, &["diff"]);

    assert!(!failed.status.success());
    assert!(String::from_utf8_lossy(&failed.stderr).contains("structurally invalid"));
}

#[test]
fn pull_conflicts_prevent_all_resource_writes_in_the_invocation() {
    let target = FakeTarget::start();
    let project = setup(&target);
    run(&project, &["fetch"]);
    let first = project.path().join("es/ingest_pipelines/Pipeline.json");
    let first_before = std::fs::read_to_string(&first).unwrap();
    let second = project.path().join("es/ingest_pipelines/Second.json");
    let original = json!({"id":"pipe-2","name":"Second","description":"original","processors":[]});
    std::fs::write(&second, serde_json::to_string_pretty(&original).unwrap()).unwrap();
    let cache_path = project
        .path()
        .join(".taku/cache/dev/es/ingest_pipelines.yaml");
    let mut observation: serde_yaml::Value =
        serde_yaml::from_str(&std::fs::read_to_string(&cache_path).unwrap()).unwrap();
    observation["resources"]["pipe-2"] = serde_yaml::to_value(json!({
        "local_hash": "baseline-that-matches-neither-side",
        "path": "es/ingest_pipelines/Second.json",
        "present": true,
        "value": {"id":"pipe-2","name":"Second","description":"remote","processors":[]},
        "guard": "guard-2"
    }))
    .unwrap();
    std::fs::write(&cache_path, serde_yaml::to_string(&observation).unwrap()).unwrap();
    let divergent =
        json!({"id":"pipe-2","name":"Second","description":"local-change","processors":[]});
    std::fs::write(&second, serde_json::to_string_pretty(&divergent).unwrap()).unwrap();

    let pulled = output(&project, &["pull", "--yes"]);

    assert_eq!(pulled.status.code(), Some(4));
    assert_eq!(std::fs::read_to_string(&first).unwrap(), first_before);
    assert!(
        std::fs::read_to_string(&second)
            .unwrap()
            .contains("local-change")
    );
}

fn setup(target: &FakeTarget) -> TempDir {
    let dir = tempfile::tempdir().unwrap();
    assert!(
        StdCommand::new("git")
            .args(["init", "-q"])
            .current_dir(dir.path())
            .status()
            .unwrap()
            .success()
    );
    run(
        &dir,
        &["init", "--layout", "single", "--environment", "dev"],
    );
    run(&dir, &["install", "elasticsearch"]);
    run(
        &dir,
        &["target", "add", "elasticsearch", "es", "--url", &target.url],
    );
    let path = dir.path().join("es/ingest_pipelines");
    std::fs::create_dir_all(&path).unwrap();
    std::fs::write(
        path.join("Pipeline.json"),
        serde_json::to_string_pretty(
            &json!({"id":"pipe-1","name":"Pipeline","description":"local","processors":[]}),
        )
        .unwrap(),
    )
    .unwrap();
    std::fs::write(
        dir.path().join("credentials.env"),
        "TOKEN=\"Bearer SENTINEL-CREDENTIAL\"\n",
    )
    .unwrap();
    let project_path = dir.path().join(".taku/project.yaml");
    let mut project: serde_yaml::Value =
        serde_yaml::from_str(&std::fs::read_to_string(&project_path).unwrap()).unwrap();
    project["environments"]["dev"]["targets"]["es"]["auth"] =
        serde_yaml::from_str("dotenv: credentials.env\nfields:\n  authorization: TOKEN\n").unwrap();
    std::fs::write(project_path, serde_yaml::to_string(&project).unwrap()).unwrap();
    dir
}

fn output(project: &TempDir, args: &[&str]) -> std::process::Output {
    Command::cargo_bin("taku")
        .unwrap()
        .current_dir(project.path())
        .arg("--output")
        .arg("json")
        .args(args)
        .output()
        .unwrap()
}

fn run(project: &TempDir, args: &[&str]) -> Value {
    let output = output(project, args);
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    serde_json::from_slice(&output.stdout).unwrap()
}

#[test]
fn fetch_status_pull_and_push_use_generic_operations_without_leaking_secrets() {
    let target = FakeTarget::start();
    let project = setup(&target);
    let desired = project.path().join("es/ingest_pipelines/Pipeline.json");
    let before = std::fs::read_to_string(&desired).unwrap();

    let fetched = run(&project, &["fetch"]);
    assert_eq!(fetched["result"][0]["outcome"], "observed");
    assert_eq!(std::fs::read_to_string(&desired).unwrap(), before);
    let cache = std::fs::read_to_string(
        project
            .path()
            .join(".taku/cache/dev/es/ingest_pipelines.yaml"),
    )
    .unwrap();
    assert!(!cache.contains("NEVER-PERSIST"));
    assert!(!cache.contains("created_date_millis"));
    assert!(!cache.contains("modified_date_millis"));
    assert!(!cache.contains("SENTINEL-CREDENTIAL"));
    assert!(
        !String::from_utf8_lossy(&output(&project, &["fetch"]).stdout)
            .contains("SENTINEL-CREDENTIAL")
    );
    assert_eq!(
        target.requests.lock().unwrap()[0].authorization.as_deref(),
        Some("Bearer SENTINEL-CREDENTIAL")
    );

    let status = run(&project, &["status"]);
    assert_eq!(status["result"][0]["state"], "drift");
    assert_eq!(
        output(&project, &["status", "--check"]).status.code(),
        Some(3)
    );
    let diff = run(&project, &["diff"]);
    assert_eq!(diff["result"][0]["id"], "pipe-1");

    run(&project, &["pull", "--yes"]);
    assert!(
        std::fs::read_to_string(&desired)
            .unwrap()
            .contains("remote")
    );
    let mut changed: Value =
        serde_json::from_str(&std::fs::read_to_string(&desired).unwrap()).unwrap();
    changed["description"] = json!("published");
    std::fs::write(&desired, serde_json::to_string_pretty(&changed).unwrap()).unwrap();
    run(
        &project,
        &["push", "--uncommitted", "allow", "--untracked", "allow"],
    );
    let requests = target.requests.lock().unwrap();
    let put = requests.iter().find(|r| r.method == "PUT").unwrap();
    assert!(put.path.starts_with("/_ingest/pipeline/pipe-1"));
    assert!(put.body.contains("published"));
    assert!(!put.body.contains("\"id\""));
    assert!(!put.body.contains("created_date_millis"));
    assert!(!put.body.contains("modified_date_millis"));
    assert!(!put.body.contains("NEVER-PERSIST"));
}

#[test]
fn target_hint_tracks_metadata_for_git_but_push_never_sends_it() {
    let target = FakeTarget::start();
    let project = setup(&target);
    std::fs::write(
        project.path().join("es/.target.yaml"),
        "schema_version: 1\nmetadata: { track: true }\n",
    )
    .unwrap();
    let desired = project.path().join("es/ingest_pipelines/Pipeline.json");

    run(&project, &["fetch"]);
    let cache = std::fs::read_to_string(
        project
            .path()
            .join(".taku/cache/dev/es/ingest_pipelines.yaml"),
    )
    .unwrap();
    assert!(cache.contains("created_date_millis"));
    assert!(cache.contains("modified_date_millis"));
    run(&project, &["pull", "--yes"]);

    let mut changed: Value =
        serde_json::from_str(&std::fs::read_to_string(&desired).unwrap()).unwrap();
    changed["created_date_millis"] = json!(9999);
    std::fs::write(&desired, serde_json::to_string_pretty(&changed).unwrap()).unwrap();
    let pushed = run(
        &project,
        &["push", "--uncommitted", "allow", "--untracked", "allow"],
    );
    assert_eq!(pushed["result"][0]["outcome"], "in_sync");
    assert!(
        target
            .requests
            .lock()
            .unwrap()
            .iter()
            .all(|request| request.method != "PUT")
    );

    changed["description"] = json!("published with provenance");
    std::fs::write(&desired, serde_json::to_string_pretty(&changed).unwrap()).unwrap();
    run(
        &project,
        &["push", "--uncommitted", "allow", "--untracked", "allow"],
    );
    let requests = target.requests.lock().unwrap();
    let put = requests
        .iter()
        .find(|request| request.method == "PUT")
        .unwrap();
    assert!(put.body.contains("published with provenance"));
    assert!(!put.body.contains("created_date_millis"));
    assert!(!put.body.contains("modified_date_millis"));
}

#[test]
fn changing_an_applicable_hint_after_fetch_invalidates_observed_state() {
    let target = FakeTarget::start();
    let project = setup(&target);
    run(&project, &["fetch"]);
    std::fs::write(
        project.path().join("es/.target.yaml"),
        "schema_version: 1\nmetadata: { track: true }\n",
    )
    .unwrap();

    let pushed = output(
        &project,
        &["push", "--uncommitted", "allow", "--untracked", "allow"],
    );
    assert!(!pushed.status.success());
    assert!(
        String::from_utf8_lossy(&pushed.stderr).contains("Observed State is structurally invalid")
    );

    run(&project, &["fetch"]);
    let still_blocked = output(
        &project,
        &["push", "--uncommitted", "allow", "--untracked", "allow"],
    );
    assert!(!still_blocked.status.success());
    assert!(String::from_utf8_lossy(&still_blocked.stderr).contains("requires Pull"));
    run(&project, &["pull", "--yes"]);
    let pushed = run(
        &project,
        &["push", "--uncommitted", "allow", "--untracked", "allow"],
    );
    assert_eq!(pushed["result"][0]["outcome"], "in_sync");

    std::fs::write(
        project.path().join("es/.target.yaml"),
        "schema_version: 1\nmetadata: { track: false }\n",
    )
    .unwrap();
    run(&project, &["fetch"]);
    let blocked = output(
        &project,
        &["push", "--uncommitted", "allow", "--untracked", "allow"],
    );
    assert!(!blocked.status.success());
    assert!(String::from_utf8_lossy(&blocked.stderr).contains("requires Pull"));
    run(&project, &["pull", "--yes"]);
    let desired =
        std::fs::read_to_string(project.path().join("es/ingest_pipelines/Pipeline.json")).unwrap();
    assert!(!desired.contains("created_date_millis"));
    assert!(!desired.contains("modified_date_millis"));
}

#[test]
fn scoped_push_checks_only_applicable_hint_git_state() {
    let target = FakeTarget::start();
    let project = setup(&target);
    let target_hint = project.path().join("es/.target.yaml");
    std::fs::write(
        &target_hint,
        "schema_version: 1\nmetadata: { track: false }\n",
    )
    .unwrap();
    run(&project, &["fetch", "es", "ingest_pipelines"]);
    run(&project, &["pull", "es", "ingest_pipelines", "--yes"]);
    assert!(
        StdCommand::new("git")
            .args(["add", "-A"])
            .current_dir(project.path())
            .status()
            .unwrap()
            .success()
    );
    assert!(
        StdCommand::new("git")
            .args([
                "-c",
                "user.name=Taku Tests",
                "-c",
                "user.email=taku@example.test",
                "commit",
                "-qm",
                "fixture",
            ])
            .current_dir(project.path())
            .status()
            .unwrap()
            .success()
    );

    std::fs::write(
        &target_hint,
        "schema_version: 1\nmetadata:\n  track: false\n",
    )
    .unwrap();
    let blocked = output(&project, &["push", "es", "ingest_pipelines"]);
    assert!(!blocked.status.success());
    assert!(String::from_utf8_lossy(&blocked.stderr).contains("uncommitted"));

    std::fs::write(
        &target_hint,
        "schema_version: 1\nmetadata: { track: false }\n",
    )
    .unwrap();
    std::fs::create_dir_all(project.path().join("es/roles")).unwrap();
    std::fs::write(
        project.path().join("es/roles/.resource.yaml"),
        "schema_version: 1\nmetadata: { track: true }\n",
    )
    .unwrap();
    let pushed = run(&project, &["push", "es", "ingest_pipelines"]);
    assert_eq!(pushed["result"][0]["outcome"], "in_sync");
}

#[test]
fn forgetting_the_last_resource_preserves_a_hint_only_type_directory() {
    let target = FakeTarget::start();
    let project = setup(&target);
    let directory = project.path().join("es/ingest_pipelines");
    let hint = directory.join(".resource.yaml");
    let bytes = "schema_version: 1\nmetadata: { track: false }\n";
    std::fs::write(&hint, bytes).unwrap();

    run(&project, &["forget", "es", "ingest_pipelines", "pipe-1"]);

    assert!(directory.is_dir());
    assert_eq!(std::fs::read_to_string(hint).unwrap(), bytes);
    assert_eq!(std::fs::read_dir(directory).unwrap().count(), 1);
}

#[test]
fn validate_rejects_tracked_metadata_overlapping_target_sensitive_fields_without_network() {
    let target = FakeTarget::start();
    let project = setup(&target);
    std::fs::remove_dir_all(project.path().join("es/ingest_pipelines")).unwrap();
    std::fs::write(
        project.path().join("es/.target.yaml"),
        "schema_version: 1\nmetadata: { track: true }\n",
    )
    .unwrap();
    let project_path = project.path().join(".taku/project.yaml");
    let mut config: serde_yaml::Value =
        serde_yaml::from_str(&std::fs::read_to_string(&project_path).unwrap()).unwrap();
    config["environments"]["dev"]["targets"]["es"]["sensitive_fields"] =
        serde_yaml::from_str("ingest_pipelines: [/created_date_millis]\n").unwrap();
    std::fs::write(project_path, serde_yaml::to_string(&config).unwrap()).unwrap();

    let validated = output(&project, &["validate"]);
    assert!(!validated.status.success());
    assert!(String::from_utf8_lossy(&validated.stderr).contains("tracked metadata field"));
    assert!(target.requests.lock().unwrap().is_empty());
}

#[test]
fn hints_for_unknown_targets_fail_before_network_access() {
    let target = FakeTarget::start();
    let project = setup(&target);
    let unknown = project.path().join("typo");
    std::fs::create_dir_all(&unknown).unwrap();
    std::fs::write(
        unknown.join(".target.yaml"),
        "schema_version: 1\nmetadata: { track: true }\n",
    )
    .unwrap();

    let failed = output(&project, &["fetch", "es", "ingest_pipelines"]);

    assert!(!failed.status.success());
    let stderr = String::from_utf8_lossy(&failed.stderr);
    assert!(stderr.contains("unknown Environment or Target"), "{stderr}");
    assert!(target.requests.lock().unwrap().is_empty());
}
