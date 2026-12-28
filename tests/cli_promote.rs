#![cfg(test)]

use assert_cmd::Command;
use serde_json::{Value, json};
use std::fs;
use std::process::Command as StdCommand;
use tempfile::TempDir;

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

fn init_single(name: &str) -> TempDir {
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
        &["init", "--layout", "single", "--environment", name],
    );
    run(&project, &["install", "elasticsearch"]);
    run(
        &project,
        &[
            "target",
            "add",
            "elasticsearch",
            "es",
            "--url",
            "http://invalid",
        ],
    );
    project
}

fn init_multi(upstream_target: &str) -> TempDir {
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
        &["init", "--layout", "multi", "--environments", "dev,prod"],
    );
    run(&project, &["install", "elasticsearch"]);
    run(
        &project,
        &[
            "target",
            "--environment",
            "dev",
            "add",
            "elasticsearch",
            "source",
            "--url",
            "http://dev.invalid",
        ],
    );
    run(
        &project,
        &[
            "target",
            "--environment",
            "prod",
            "add",
            "elasticsearch",
            "destination",
            "--url",
            "http://prod.invalid",
        ],
    );
    let project_path = project.path().join(".taku/project.yaml");
    let mut config: serde_yaml::Value =
        serde_yaml::from_str(&std::fs::read_to_string(&project_path).unwrap()).unwrap();
    config["environments"]["prod"]["from"] = serde_yaml::Value::String("dev".into());
    config["environments"]["prod"]["targets"]["destination"]["from"] =
        serde_yaml::Value::String(upstream_target.into());
    std::fs::write(&project_path, serde_yaml::to_string(&config).unwrap()).unwrap();
    run(&project, &["context", "set", "prod"]);
    project
}

#[test]
fn promotes_complete_universal_resources_through_destination_owned_mapping() {
    let project = init_multi("source");
    let source = project.path().join("dev/source/ingest_pipelines");
    std::fs::create_dir_all(&source).unwrap();
    std::fs::write(
        source.join(".resource.yaml"),
        "schema_version: 1\nmetadata: { track: true }\n",
    )
    .unwrap();
    std::fs::write(
        source.join("Pipeline.json"),
        serde_json::to_string_pretty(&json!({
            "id":"pipe-1",
            "name":"Pipeline",
            "processors":[],
            "created_date_millis": 1000
        }))
        .unwrap(),
    )
    .unwrap();
    let destination_directory = project.path().join("prod/destination/ingest_pipelines");
    std::fs::create_dir_all(&destination_directory).unwrap();
    let destination_hint = destination_directory.join(".resource.yaml");
    let destination_hint_bytes = "schema_version: 1\nmetadata: { track: false }\n";
    std::fs::write(&destination_hint, destination_hint_bytes).unwrap();
    let result = run(&project, &["promote"]);
    assert_eq!(result["result"][0]["outcome"], "promoted");
    let destination = project
        .path()
        .join("prod/destination/ingest_pipelines/Pipeline.json");
    assert!(destination.is_file());
    let promoted =
        serde_json::from_str::<Value>(&std::fs::read_to_string(destination).unwrap()).unwrap();
    assert_eq!(promoted["id"], "pipe-1");
    assert!(promoted.get("created_date_millis").is_none());
    assert_eq!(
        std::fs::read_to_string(destination_hint).unwrap(),
        destination_hint_bytes
    );
    assert!(source.join(".resource.yaml").is_file());
}

#[test]
fn promotion_rejects_a_filename_owned_by_another_id_before_writing_the_route() {
    let project = init_multi("source");
    let source = project.path().join("dev/source/ilm_policies");
    let destination = project.path().join("prod/destination/ilm_policies");
    fs::create_dir_all(&source).unwrap();
    fs::create_dir_all(&destination).unwrap();
    fs::write(source.join("first.json"), r#"{"_taku":{"id":"a"}}"#).unwrap();
    fs::write(
        source.join("logs-prod.json"),
        r#"{"_taku":{"id":"logs.prod"}}"#,
    )
    .unwrap();
    let occupied = destination.join("logs-prod.json");
    let original = r#"{"_taku":{"id":"logs-prod"}}"#;
    fs::write(&occupied, original).unwrap();

    Command::cargo_bin("taku")
        .unwrap()
        .current_dir(project.path())
        .arg("promote")
        .assert()
        .code(2)
        .stderr(predicates::str::contains(
            "Promotion destination already occupied",
        ));

    assert_eq!(fs::read_to_string(occupied).unwrap(), original);
    assert!(!destination.join("first.json").exists());
}

#[test]
fn promotion_updates_an_existing_id_at_its_disambiguated_path() {
    let source = init_single("dev");
    let destination = init_single("prod");
    let from = source.path().join("es/ilm_policies");
    let to = destination.path().join("es/ilm_policies");
    fs::create_dir_all(&from).unwrap();
    fs::create_dir_all(&to).unwrap();
    let desired = json!({"_taku":{"id":"logs.prod"},"policy":{"phases":{}}});
    fs::write(from.join("logs-prod.json"), desired.to_string()).unwrap();
    let original = r#"{"_taku":{"id":"logs-prod"}}"#;
    fs::write(to.join("logs-prod.json"), original).unwrap();
    let matching = to.join("logs-prod-9030e9c3.json");
    fs::write(&matching, r#"{"_taku":{"id":"logs.prod"}}"#).unwrap();

    cross_project_command(&source, &destination, "es", "es")
        .assert()
        .success();

    assert_eq!(
        fs::read_to_string(to.join("logs-prod.json")).unwrap(),
        original
    );
    assert_eq!(
        serde_json::from_slice::<Value>(&fs::read(matching).unwrap()).unwrap(),
        desired
    );
    assert_eq!(fs::read_dir(to).unwrap().count(), 2);
}

#[test]
fn promotion_respects_deletion_markers_with_a_different_stem() {
    let project = init_multi("source");
    let source = project.path().join("dev/source/ilm_policies");
    let destination = project.path().join("prod/destination/ilm_policies");
    fs::create_dir_all(&source).unwrap();
    fs::create_dir_all(&destination).unwrap();
    fs::write(source.join("new.json"), r#"{"_taku":{"id":"logs.prod"}}"#).unwrap();
    let marker = destination.join("existing.delete.yaml");
    let original = json!({
        "schema_version": 1, "environment": "prod", "target": "destination",
        "type": "ilm_policies", "id": "logs.prod", "guard": "original",
        "source_path": "prod/destination/ilm_policies/existing.json"
    })
    .to_string();
    fs::write(&marker, &original).unwrap();
    Command::cargo_bin("taku")
        .unwrap()
        .current_dir(project.path())
        .arg("promote")
        .assert()
        .code(2)
        .stderr(predicates::str::contains("Deletion Marker for logs.prod"));
    assert_eq!(fs::read_to_string(marker).unwrap(), original);
    assert!(!destination.join("new.json").exists());
}

#[test]
fn promotion_rejects_different_identity_rules_at_equal_catalog_versions() {
    let source = init_single("dev");
    let destination = init_single("prod");
    let installed = destination
        .path()
        .join(".taku/applications/elasticsearch/version-9.yaml");
    let mut definition: Value = serde_yaml::from_slice(&fs::read(&installed).unwrap()).unwrap();
    definition["resource_types"]["ingest_pipelines"][0]["id"]["pointers"] = json!(["/kind", "/id"]);
    fs::write(installed, serde_yaml::to_string(&definition).unwrap()).unwrap();
    cross_project_command(&source, &destination, "es", "es")
        .assert()
        .code(2)
        .stderr(predicates::str::contains("not exactly compatible"));
}

#[test]
fn multi_promotion_checks_identity_rules_selected_by_each_target_version() {
    let project = init_multi("source");
    let root = project.path();
    let from = root.join("dev/source/widgets");
    fs::create_dir_all(&from).unwrap();
    fs::write(from.join("one.json"), r#"{"id":"one","kind":"case"}"#).unwrap();
    for (target, version, constraint) in [
        ("dev/source", "9.2.0", "<9.4.0"),
        ("prod/destination", "9.4.1", ">=9.4.0"),
    ] {
        let file = root.join(format!(".taku/baselines/{target}.yaml"));
        fs::create_dir_all(file.parent().unwrap()).unwrap();
        let baseline = json!({
            "schema_version": 1, "application_version": version,
            "catalog_version": "test", "definitions": {"widgets": constraint}
        });
        fs::write(file, baseline.to_string()).unwrap();
    }
    let definition = json!({
        "version": "<9.4.0", "id": {"pointer": "/id", "scope": "universal"},
        "namespaced": false,
        "display_name": {"strategy": "id"},
        "operations": {
            "read": {"method": "GET", "path": "/widgets/{id}"},
            "upsert": {"method": "PUT", "path": "/widgets/{id}"}
        }
    });
    let mut later = definition.clone();
    later["version"] = json!(">=9.4.0");
    let installed = root.join(".taku/applications/elasticsearch/version-9.yaml");
    let catalog = json!({
        "schema_version": 1, "version": "test",
        "application": {"name": "elasticsearch", "version": ">=9.0.0, <10.0.0"},
        "resource_types": {"widgets": [definition, later]}
    });
    for (field, value) in [
        (
            "/id",
            json!({"pointer":"/id","scope":"universal","pointers":["/kind","/id"]}),
        ),
        ("/id/scope", json!("target")),
        ("/id/pointer", json!("/kind")),
        ("/namespaced", json!(true)),
    ] {
        let mut incompatible = catalog.clone();
        *incompatible["resource_types"]["widgets"][1]
            .pointer_mut(field)
            .unwrap() = value;
        fs::write(&installed, incompatible.to_string()).unwrap();
        Command::cargo_bin("taku")
            .unwrap()
            .current_dir(root)
            .arg("promote")
            .assert()
            .code(2)
            .stderr(predicates::str::contains(
                "incompatible Resource identities",
            ));
        assert!(!root.join("prod/destination/widgets").exists());
    }
    fs::write(&installed, catalog.to_string()).unwrap();
    run(&project, &["promote"]);
    assert!(root.join("prod/destination/widgets/one.json").exists());
}

#[test]
fn multi_promotion_rejects_unknown_explicit_targets() {
    let project = init_multi("source");
    for (option, environment) in [("--from-target", "dev"), ("--to-target", "prod")] {
        Command::cargo_bin("taku")
            .unwrap()
            .current_dir(project.path())
            .args(["promote", option, "missing"])
            .assert()
            .code(2)
            .stderr(format!(
                "error: unknown Target missing in Environment {environment}\n"
            ));
    }
}

#[test]
fn multi_promotion_skips_unresolved_implicit_source_targets() {
    let project = init_multi("missing");
    for args in [&["promote"][..], &["promote", "--to-target", "destination"]] {
        let result = run(&project, args);
        assert_eq!(result["result"][0]["outcome"], "skipped_unresolved");
        assert_eq!(result["result"][0]["from_target"], "missing");
        assert_eq!(result["result"][0]["to_target"], "destination");
    }
}

#[test]
fn cross_project_promotion_rejects_unknown_explicit_targets() {
    let source = init_single("dev");
    let destination = init_single("prod");
    for (from, to, environment) in [("missing", "es", "dev"), ("es", "missing", "prod")] {
        cross_project_command(&source, &destination, from, to)
            .assert()
            .code(2)
            .stderr(format!(
                "error: unknown Target missing in Environment {environment}\n"
            ));
    }
}

#[test]
fn cross_project_promotion_requires_exact_installed_application_compatibility() {
    let source = init_single("dev");
    let destination = init_single("prod");
    let resources = source.path().join("es/ingest_pipelines");
    std::fs::create_dir_all(&resources).unwrap();
    std::fs::write(
        resources.join("Pipeline.json"),
        r#"{"id":"pipe-1","name":"Pipeline","processors":[]}"#,
    )
    .unwrap();
    let installed = destination
        .path()
        .join(".taku/applications/elasticsearch/version-9.yaml");
    let mut definition: serde_yaml::Value =
        serde_yaml::from_str(&std::fs::read_to_string(&installed).unwrap()).unwrap();
    definition["version"] = serde_yaml::Value::String("different".into());
    std::fs::write(&installed, serde_yaml::to_string(&definition).unwrap()).unwrap();

    let output = cross_project_command(&source, &destination, "es", "es")
        .output()
        .unwrap();

    assert!(!output.status.success());
    assert!(String::from_utf8_lossy(&output.stderr).contains("not exactly compatible"));
    assert!(
        !destination
            .path()
            .join("es/ingest_pipelines/Pipeline.json")
            .exists()
    );
}

fn cross_project_command(source: &TempDir, destination: &TempDir, from: &str, to: &str) -> Command {
    let mut command = Command::cargo_bin("taku").unwrap();
    command.current_dir(destination.path()).args([
        "promote",
        "--from-project",
        source.path().to_str().unwrap(),
        "--from-target",
        from,
        "--to-target",
        to,
    ]);
    command
}
