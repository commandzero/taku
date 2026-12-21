use assert_cmd::Command;
use serde_json::{Value, json};
use std::collections::{BTreeMap, VecDeque};
use std::process::Command as StdCommand;
use std::sync::{
    Arc, Mutex,
    atomic::{AtomicBool, Ordering},
};
use std::thread;
use std::time::Duration;
use tempfile::TempDir;
use tiny_http::{Header, Response, Server};

#[path = "cli_elasticsearch/api.rs"]
mod api;
use api::{FakeEnrichApi, ScriptedApi};

fn project() -> TempDir {
    project_at("http://127.0.0.1:1")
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
    // Exercise projects created before the storage setting existed.
    let config = project.path().join(".taku/project.yaml");
    let text = std::fs::read_to_string(&config).unwrap();
    std::fs::write(config, text.replace("resource_format: toon\n", "")).unwrap();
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

#[path = "cli_elasticsearch/upsert.rs"]
mod upsert;
use upsert::*;
fn assert_catalog(kind: &str, file: &str, body: &str, id: &str) {
    let project = project();
    let directory = project.path().join("es").join(kind);
    std::fs::create_dir_all(&directory).unwrap();
    std::fs::write(directory.join(file), body).unwrap();
    assert_eq!(run(&project, &["validate"])["result"]["valid"], true);
    assert_eq!(run(&project, &["list", "es", kind])["result"][0]["id"], id);
}

#[test]
fn embedded_elasticsearch_catalog_recognizes_snapshot_repositories() {
    assert_catalog(
        "snapshot_repositories",
        "backups.json",
        r#"{
  "id": "backups",
  "type": "fs",
  "settings": { "location": "backups" }
}"#,
        "backups",
    );
}

#[test]
fn embedded_elasticsearch_catalog_recognizes_legacy_index_templates() {
    assert_catalog(
        "legacy_index_templates",
        "legacy-logs.json",
        r#"{
  "id": "legacy-logs",
  "index_patterns": ["legacy-logs-*"],
  "order": 10,
  "settings": { "number_of_shards": 1 }
}"#,
        "legacy-logs",
    );
}

#[test]
fn embedded_elasticsearch_catalog_recognizes_security_role_mappings() {
    assert_catalog(
        "role_mappings",
        "admins.json",
        r#"{
  "id": "admins",
  "enabled": true,
  "roles": ["superuser"],
  "rules": { "field": { "groups": "cn=admins,dc=example,dc=com" } },
  "metadata": {}
}"#,
        "admins",
    );
}

#[test]
fn embedded_elasticsearch_catalog_recognizes_snapshot_lifecycle_policies() {
    assert_catalog(
        "slm_policies",
        "daily.json",
        r#"{
  "id": "daily",
  "policy": {
    "schedule": "0 30 1 * * ?",
    "name": "<daily-{now/d}>",
    "repository": "backups",
    "config": { "indices": ["logs-*"] },
    "retention": { "expire_after": "30d", "min_count": 1 }
  }
}"#,
        "daily",
    );
}

#[test]
fn embedded_elasticsearch_catalog_recognizes_ccr_auto_follow_patterns() {
    assert_catalog(
        "ccr_auto_follow_patterns",
        "logs.json",
        r#"{
  "name": "logs",
  "pattern": {
    "remote_cluster": "leader",
    "leader_index_patterns": ["logs-*"]
  }
}"#,
        "logs",
    );
}

#[test]
fn embedded_elasticsearch_catalog_recognizes_target_scoped_cluster_settings() {
    assert_catalog(
        "cluster_settings",
        "cluster-settings.json",
        r#"{
  "id": "cluster-settings",
  "persistent": { "cluster.max_shards_per_node": "1000" },
  "transient": {}
}"#,
        "cluster-settings",
    );
}

#[test]
fn enrich_policy_types_round_trip_from_dynamic_response_keys() {
    let api = FakeEnrichApi::start();
    let project = project_at(&api.url);

    let listed = run(&project, &["list", "--remote", "es", "enrich_policies"]);

    assert_eq!(listed["result"].as_array().unwrap().len(), 2);
    let mut ids: Vec<_> = listed["result"]
        .as_array()
        .unwrap()
        .iter()
        .map(|resource| resource["id"].as_str().unwrap())
        .collect();
    ids.sort_unstable();
    assert_eq!(ids, ["places", "users"]);
    run(&project, &["add", "es", "enrich_policies", "users"]);
    let resource = std::fs::read_to_string(
        std::fs::read_dir(project.path().join("es/enrich_policies"))
            .unwrap()
            .next()
            .unwrap()
            .unwrap()
            .path(),
    )
    .unwrap();
    assert!(resource.contains(r#""policy_type": "match""#));
    assert!(resource.contains(r#""name": "users""#));
    assert!(!resource.contains("elasticsearch_version"));
}

#[path = "cli_elasticsearch/templates.rs"]
mod templates;
#[test]
fn snapshot_repositories_use_normalized_put_and_delete_operations() {
    let api = ScriptedApi::start();
    api.respond(
        "GET",
        "/_snapshot/backups",
        200,
        r#"{"backups":{"type":"fs","uuid":"server-only","settings":{"location":"before"}}}"#,
    );
    api.respond(
        "GET",
        "/_snapshot",
        200,
        r#"{"backups":{"type":"fs","uuid":"server-only","settings":{"location":"before"}}}"#,
    );
    api.respond("PUT", "/_snapshot/backups", 200, r#"{"acknowledged":true}"#);
    api.respond(
        "DELETE",
        "/_snapshot/backups",
        200,
        r#"{"acknowledged":true}"#,
    );
    let project = project_at(&api.url);
    run(&project, &["add", "es", "snapshot_repositories", "backups"]);
    run(
        &project,
        &["fetch", "es", "snapshot_repositories", "backups"],
    );
    let resource = project.path().join("es/snapshot_repositories/backups.json");
    let mut value: Value =
        serde_json::from_str(&std::fs::read_to_string(&resource).unwrap()).unwrap();
    assert!(value.get("uuid").is_none());
    value["settings"]["location"] = json!("after");
    std::fs::write(&resource, serde_json::to_string_pretty(&value).unwrap()).unwrap();

    run(
        &project,
        &[
            "push",
            "es",
            "snapshot_repositories",
            "backups",
            "--uncommitted",
            "allow",
            "--untracked",
            "allow",
        ],
    );
    run(
        &project,
        &["fetch", "es", "snapshot_repositories", "backups"],
    );
    run(
        &project,
        &["remove", "es", "snapshot_repositories", "backups"],
    );
    run(
        &project,
        &[
            "push",
            "es",
            "snapshot_repositories",
            "backups",
            "--uncommitted",
            "allow",
            "--untracked",
            "allow",
        ],
    );

    let requests = api.requests.lock().unwrap();
    let put = requests
        .iter()
        .find(|request| request.method == "PUT")
        .unwrap();
    assert_eq!(put.path, "/_snapshot/backups");
    assert_eq!(
        serde_json::from_str::<Value>(&put.body).unwrap(),
        json!({"type":"fs","settings":{"location":"after"}})
    );
    assert!(
        requests
            .iter()
            .any(|request| { request.method == "DELETE" && request.path == "/_snapshot/backups" })
    );
}

#[test]
fn legacy_index_templates_use_update_and_delete_operations() {
    let response = r#"{"legacy-logs":{"index_patterns":["legacy-*"],"order":1,"settings":{}}}"#;
    assert_upsert_lifecycle(UpsertExercise {
        resource_type: "legacy_index_templates",
        id: "legacy-logs",
        list_path: "/_template",
        read_path: "/_template/legacy-logs",
        put_path: "/_template/legacy-logs",
        delete_path: "/_template/legacy-logs",
        list_response: response,
        read_response: response,
        desired: json!({
            "id": "legacy-logs",
            "index_patterns": ["legacy-logs-*"],
            "order": 2,
            "settings": {"number_of_shards": 1}
        }),
        expected_wire: json!({
            "index_patterns": ["legacy-logs-*"],
            "order": 2,
            "settings": {"number_of_shards": 1}
        }),
    });
}

#[test]
fn role_mappings_use_normalized_upsert_and_delete_operations() {
    let response = r#"{"admins":{"enabled":true,"roles":["viewer"],"rules":{"field":{"username":"*"}},"metadata":{}}}"#;
    assert_upsert_lifecycle(UpsertExercise {
        resource_type: "role_mappings",
        id: "admins",
        list_path: "/_security/role_mapping",
        read_path: "/_security/role_mapping/admins",
        put_path: "/_security/role_mapping/admins",
        delete_path: "/_security/role_mapping/admins",
        list_response: response,
        read_response: response,
        desired: json!({
            "id": "admins",
            "enabled": true,
            "roles": ["superuser"],
            "rules": {"field": {"groups": "cn=admins,dc=example,dc=com"}},
            "metadata": {"managed_by": "taku"}
        }),
        expected_wire: json!({
            "enabled": true,
            "roles": ["superuser"],
            "rules": {"field": {"groups": "cn=admins,dc=example,dc=com"}},
            "metadata": {"managed_by": "taku"}
        }),
    });
}

#[test]
fn slm_policies_drop_execution_metadata_and_write_only_the_policy() {
    let response = r#"{
  "daily": {
    "version": 7,
    "modified_date_millis": 123,
    "next_execution_millis": 456,
    "stats": {"snapshots_taken": 2},
    "policy": {
      "schedule": "0 30 1 * * ?",
      "name": "<daily-{now/d}>",
      "repository": "backups",
      "config": {"indices": ["logs-*"]}
    }
  }
}"#;
    let policy = json!({
        "schedule": "0 0 2 * * ?",
        "name": "<daily-{now/d}>",
        "repository": "backups",
        "config": {"indices": ["logs-*"]},
        "retention": {"expire_after": "30d"}
    });
    assert_upsert_lifecycle(UpsertExercise {
        resource_type: "slm_policies",
        id: "daily",
        list_path: "/_slm/policy",
        read_path: "/_slm/policy/daily",
        put_path: "/_slm/policy/daily",
        delete_path: "/_slm/policy/daily",
        list_response: response,
        read_response: response,
        desired: json!({"id": "daily", "policy": policy.clone()}),
        expected_wire: policy,
    });
}

#[test]
fn ilm_policies_drop_version_metadata_and_write_only_the_policy() {
    let response = r#"{
  "logs": {
    "version": 3,
    "modified_date": "2026-08-15T00:00:00Z",
    "in_use_by": {"indices": [], "data_streams": [], "composable_templates": []},
    "policy": {"phases": {"delete": {"min_age": "30d", "actions": {"delete": {}}}}}
  }
}"#;
    let policy = json!({
        "phases": {"delete": {"min_age": "14d", "actions": {"delete": {}}}}
    });
    assert_upsert_lifecycle(UpsertExercise {
        resource_type: "ilm_policies",
        id: "logs",
        list_path: "/_ilm/policy",
        read_path: "/_ilm/policy/logs",
        put_path: "/_ilm/policy/logs",
        delete_path: "/_ilm/policy/logs",
        list_response: response,
        read_response: response,
        desired: json!({"id": "logs", "policy": policy.clone()}),
        expected_wire: policy,
    });
}

#[test]
fn ccr_auto_follow_patterns_drop_active_state_and_write_only_the_pattern() {
    let response = r#"{
  "patterns": [{
    "name": "logs",
    "pattern": {
      "active": false,
      "remote_cluster": "leader",
      "leader_index_patterns": ["logs-*"]
    }
  }]
}"#;
    let pattern = json!({
        "remote_cluster": "leader",
        "leader_index_patterns": ["logs-prod-*"]
    });
    assert_upsert_lifecycle(UpsertExercise {
        resource_type: "ccr_auto_follow_patterns",
        id: "logs",
        list_path: "/_ccr/auto_follow",
        read_path: "/_ccr/auto_follow/logs",
        put_path: "/_ccr/auto_follow/logs",
        delete_path: "/_ccr/auto_follow/logs",
        list_response: response,
        read_response: response,
        desired: json!({"name": "logs", "pattern": pattern.clone()}),
        expected_wire: pattern,
    });
}

#[test]
fn cluster_settings_use_a_target_scoped_update_operation() {
    let api = ScriptedApi::start();
    api.respond(
        "GET",
        "/_cluster/settings?flat_settings=true",
        200,
        r#"{"persistent":{"cluster.max_shards_per_node":"1000"},"transient":{}}"#,
    );
    api.respond("PUT", "/_cluster/settings", 200, r#"{"acknowledged":true}"#);
    let project = project_at(&api.url);
    let directory = project.path().join("es/cluster_settings");
    std::fs::create_dir_all(&directory).unwrap();
    let resource = directory.join("cluster-settings.json");
    std::fs::write(
        &resource,
        serde_json::to_string_pretty(&json!({
            "id": "cluster-settings",
            "persistent": {"cluster.max_shards_per_node": "1000"},
            "transient": {}
        }))
        .unwrap(),
    )
    .unwrap();
    run(
        &project,
        &["fetch", "es", "cluster_settings", "cluster-settings"],
    );
    let mut desired: Value =
        serde_json::from_str(&std::fs::read_to_string(&resource).unwrap()).unwrap();
    desired["persistent"]["cluster.max_shards_per_node"] = json!("1200");
    std::fs::write(&resource, serde_json::to_string_pretty(&desired).unwrap()).unwrap();

    run(
        &project,
        &[
            "push",
            "es",
            "cluster_settings",
            "cluster-settings",
            "--uncommitted",
            "allow",
            "--untracked",
            "allow",
        ],
    );

    let requests = api.requests.lock().unwrap();
    let put = requests
        .iter()
        .find(|request| request.method == "PUT")
        .unwrap();
    assert_eq!(put.path, "/_cluster/settings");
    assert_eq!(
        serde_json::from_str::<Value>(&put.body).unwrap(),
        json!({
            "persistent": {"cluster.max_shards_per_node": "1200"},
            "transient": {}
        })
    );
}

#[path = "cli_elasticsearch/enrich.rs"]
mod enrich;
