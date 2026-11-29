use super::{FakeTarget, run, setup};
use serde_json::{Value, json};
use std::fs;

const CATALOG: &str = r#"schema_version: 1
version: sanitization-fixture
application: { name: elasticsearch, version: ">=9.0.0, <10.0.0" }
resource_types:
  ingest_pipelines:
    - id: { pointer: /id, scope: universal }
      display_name: { pointer: /name, strategy: name }
      guard_pointer: /version
      sensitive_fields: [/payload/wire_marker, /catalog_marker, /audit/1/marker]
      metadata: { fields: [/audit/0] }
      transformations:
        - { kind: extract, pointer: /payload }
        - { kind: embedded_json, pointer: /settings }
      operations:
        read: { method: GET, path: "/_ingest/pipeline/{id}", extract: "/{id}" }
        upsert: { method: PUT, path: "/_ingest/pipeline/{id}" }
"#;

#[test]
fn normalized_sensitive_fields_are_absent_from_diff_cache_and_pull() {
    let target = FakeTarget::with_pipeline(json!({
        "version": "fixture-guard",
        "payload": {
            "id": "pipe-1",
            "name": "Pipeline",
            "wire_marker": "fixture-wire",
            "catalog_marker": "fixture-catalog",
            "audit": [{"time": 1}, {"marker": "fixture-array", "keep": true}],
            "settings": r#"{"target_marker":"fixture-target","enabled":true}"#
        }
    }));
    let project = setup(&target);
    fs::write(
        project
            .path()
            .join(".taku/applications/elasticsearch/version-9.yaml"),
        CATALOG,
    )
    .unwrap();
    let project_file = project.path().join(".taku/project.yaml");
    let mut config: serde_yaml::Value =
        serde_yaml::from_str(&fs::read_to_string(&project_file).unwrap()).unwrap();
    config["environments"]["dev"]["targets"]["es"]["sensitive_fields"] =
        serde_yaml::from_str("ingest_pipelines: [/settings/target_marker]").unwrap();
    fs::write(project_file, serde_yaml::to_string(&config).unwrap()).unwrap();

    let fetched = run(&project, &["fetch"]);
    assert_eq!(fetched["result"][0]["outcome"], "observed");
    let expected = json!({
        "_taku": {"id": "pipe-1"},
        "id": "pipe-1",
        "name": "Pipeline",
        "audit": [{"keep": true}],
        "settings": {"enabled": true}
    });
    let diff = run(&project, &["diff"]);
    assert_eq!(diff["result"][0]["observed"], expected);
    let cache_path = project
        .path()
        .join(".taku/cache/dev/es/ingest_pipelines.yaml");
    let cache: Value = serde_yaml::from_str(&fs::read_to_string(cache_path).unwrap()).unwrap();
    assert_eq!(cache["resources"]["pipe-1"]["value"], expected);
    assert_eq!(cache["resources"]["pipe-1"]["guard"], "fixture-guard");

    run(&project, &["pull", "--yes"]);
    let path = project.path().join("es/ingest_pipelines/Pipeline.json");
    let pulled: Value = serde_json::from_str(&fs::read_to_string(path).unwrap()).unwrap();
    assert_eq!(pulled, expected);
}
