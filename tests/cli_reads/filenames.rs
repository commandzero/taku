use super::{Api, output, project_at, run};
use serde_json::{Value, json};
use std::fs;
use tempfile::TempDir;

fn policies(_: &str) -> Value {
    json!({
        "logs.prod": {"policy": {}},
        "logs-prod": {"policy": {}},
        "logs-prod-9030e9c3": {"policy": {}}
    })
}

fn pipelines(_: &str) -> Value {
    json!({
        "a-common01": {"name": "pipeline", "processors": []},
        "b-common01": {"name": "pipeline", "processors": []}
    })
}

fn configure_display(project: &TempDir, resource_type: &str, policy: Value) {
    configure_type(project, resource_type, |rt| {
        rt["display_name"] = serde_yaml::to_value(policy).unwrap();
    });
}

fn configure_type(
    project: &TempDir,
    resource_type: &str,
    edit: impl FnOnce(&mut serde_yaml::Value),
) {
    let path = project
        .path()
        .join(".taku/applications/elasticsearch/version-9.yaml");
    let mut catalog: serde_yaml::Value = serde_yaml::from_slice(&fs::read(&path).unwrap()).unwrap();
    edit(&mut catalog["resource_types"][resource_type][0]);
    fs::write(path, serde_yaml::to_string(&catalog).unwrap()).unwrap();
}

fn assert_id(project: &TempDir, path: &str, expected: &str) {
    let bytes = fs::read(project.path().join(path)).unwrap();
    let document: Value = toon_format::decode_strict(std::str::from_utf8(&bytes).unwrap()).unwrap();
    assert_eq!(document["_taku"]["id"], expected);
}

#[test]
fn sanitized_names_reserve_other_resources_preferred_filenames_before_using_a_digest() {
    let api = Api::start(policies);
    let project = project_at(&api.url);
    run(
        &project,
        &[
            "add",
            "es",
            "ilm_policies",
            "logs.prod",
            "logs-prod-9030e9c3",
            "logs-prod",
        ],
    );
    assert_id(&project, "es/ilm_policies/logs-prod.toon", "logs-prod");
    assert_id(
        &project,
        "es/ilm_policies/logs-prod-9030e9c3.toon",
        "logs-prod-9030e9c3",
    );
    assert_id(
        &project,
        "es/ilm_policies/logs-prod-9030e9c310f72c85.toon",
        "logs.prod",
    );
    let listed = run(&project, &["list", "es", "ilm_policies"]);
    assert_eq!(listed["result"].as_array().unwrap().len(), 3);
}

#[test]
fn matching_display_names_and_short_ids_use_the_full_id_to_break_ties() {
    let api = Api::start(pipelines);
    let project = project_at(&api.url);
    run(
        &project,
        &["add", "es", "ingest_pipelines", "b-common01", "a-common01"],
    );
    assert_id(
        &project,
        "es/ingest_pipelines/pipeline-common01.toon",
        "a-common01",
    );
    assert_id(
        &project,
        "es/ingest_pipelines/pipeline-common01-88338e83.toon",
        "b-common01",
    );
}

#[test]
fn adding_a_colliding_id_later_preserves_the_existing_file() {
    let api = Api::start(policies);
    let project = project_at(&api.url);
    configure_display(&project, "ilm_policies", json!({"strategy": "id"}));
    run(&project, &["add", "es", "ilm_policies", "logs.prod"]);
    let original = project.path().join("es/ilm_policies/logs-prod.toon");
    let bytes = fs::read(&original).unwrap();
    run(&project, &["add", "es", "ilm_policies", "logs-prod"]);
    assert_eq!(fs::read(original).unwrap(), bytes);
    assert_id(
        &project,
        "es/ilm_policies/logs-prod-123a5261.toon",
        "logs-prod",
    );
}

#[test]
fn invalid_fallback_destination_prevents_all_writes() {
    let api = Api::start(policies);
    let project = project_at(&api.url);
    let dir = project.path().join("es/ilm_policies");
    let invalid = dir.join("logs-prod-9030e9c3.toon");
    fs::create_dir_all(&invalid).unwrap();
    let args = ["add", "es", "ilm_policies", "logs.prod", "logs-prod"];
    let rejected = output(&project, &args);
    assert!(!rejected.status.success());
    assert!(String::from_utf8_lossy(&rejected.stderr).contains("wrong file type"));
    assert!(invalid.is_dir());
    assert!(!dir.join("logs-prod.toon").exists());
}

#[test]
fn occupied_staging_file_is_preserved() {
    let api = Api::start(policies);
    let project = project_at(&api.url);
    let dir = project.path().join("es/ilm_policies");
    fs::create_dir_all(&dir).unwrap();
    let staging = dir.join("logs-prod.taku.tmp");
    fs::write(&staging, "not ours").unwrap();
    let rejected = output(&project, &["add", "es", "ilm_policies", "logs.prod"]);
    assert!(!rejected.status.success());
    assert_eq!(fs::read_to_string(staging).unwrap(), "not ours");
    assert!(!dir.join("logs-prod.toon").exists());
}

#[cfg(unix)]
#[test]
fn a_dangling_symlink_is_never_a_free_destination() {
    let api = Api::start(policies);
    let project = project_at(&api.url);
    let dir = project.path().join("es/ilm_policies");
    fs::create_dir_all(&dir).unwrap();
    let link = dir.join("logs-prod.toon");
    let outside = project.path().join("outside");
    std::os::unix::fs::symlink(&outside, &link).unwrap();
    let rejected = output(&project, &["add", "es", "ilm_policies", "logs.prod"]);
    assert!(!rejected.status.success());
    assert!(link.is_symlink());
    assert!(!outside.exists());
    assert_eq!(fs::read_dir(dir).unwrap().count(), 1);
}

#[test]
fn duplicate_unique_names_are_rejected_before_writes_even_after_a_manual_rename() {
    let api = Api::start(pipelines);
    let project = project_at(&api.url);
    configure_display(
        &project,
        "ingest_pipelines",
        json!({"strategy":"name", "unique":true}),
    );
    let dir = project.path().join("es/ingest_pipelines");
    let both = ["add", "es", "ingest_pipelines", "a-common01", "b-common01"];
    let rejected = output(&project, &both);
    assert!(!rejected.status.success());
    assert!(String::from_utf8_lossy(&rejected.stderr).contains("Display Name collision"));
    assert!(!dir.join("pipeline.toon").exists());
    run(&project, &both[..4]);
    fs::rename(dir.join("pipeline.toon"), dir.join("custom.toon")).unwrap();
    let next = output(&project, &["add", "es", "ingest_pipelines", "b-common01"]);
    assert!(!next.status.success());
    assert!(String::from_utf8_lossy(&next.stderr).contains("Display Name collision"));
    assert_eq!(fs::read_dir(dir).unwrap().count(), 1);
}

#[test]
fn concurrent_adds_cannot_overwrite_the_same_sanitized_path() {
    let api = Api::start(policies);
    let project = project_at(&api.url);
    std::thread::scope(|scope| {
        for id in ["logs-prod", "logs.prod"] {
            let project = &project;
            scope.spawn(move || run(project, &["add", "es", "ilm_policies", id]));
        }
    });
    let listed = run(&project, &["list", "es", "ilm_policies"]);
    assert_eq!(listed["result"][0]["id"], "logs-prod");
    assert_eq!(listed["result"][1]["id"], "logs.prod");
}

#[test]
fn pending_deletions_reserve_their_id_and_filename_stem() {
    let api = Api::start(policies);
    let project = project_at(&api.url);
    let dir = project.path().join("es/ilm_policies");
    for command in ["add", "fetch", "remove"] {
        run(&project, &[command, "es", "ilm_policies", "logs.prod"]);
    }
    let original = dir.join("logs-prod.delete.yaml");
    let previous = fs::read(&original).unwrap();
    let add = output(&project, &["add", "es", "ilm_policies", "logs.prod"]);
    assert!(!add.status.success());
    assert!(String::from_utf8_lossy(&add.stderr).contains("pending Deletion Marker"));
    for command in ["add", "fetch", "remove"] {
        run(&project, &[command, "es", "ilm_policies", "logs-prod"]);
    }
    assert_eq!(fs::read(original).unwrap(), previous);
    assert!(dir.join("logs-prod-123a5261.delete.yaml").is_file());
}

fn configure_projection(project: &TempDir) {
    configure_type(project, "ingest_pipelines", |rt| {
        rt["filesystem"] = serde_yaml::from_str(
            r"split: frontmatter_markdown
merge: frontmatter_markdown
frontmatter_markdown:
  document: NOTES.md
  body_pointer: /content
  referenced_files:
    pointer: /files
    path_pointer: /relativePath
    name_pointer: /name
    content_pointer: /content
    extension: md",
        )
        .unwrap();
    });
}

#[test]
fn a_long_projected_name_can_use_the_full_collision_digest() {
    let prefix = "x".repeat(151);
    let name = "x".repeat(310);
    let api = Api::start(move |_| json!({"p": {"id": "p", "name": name, "content": "notes"}}));
    let project = project_at(&api.url);
    configure_projection(&project);
    let dir = project.path().join("es/ingest_pipelines");
    let digest = "148de9c5a7a44d19e56cd9ae1a554bf67847afb0c58f6e12fa29ac7ddfca9940";
    let preferred = format!("{prefix}-{digest:.8}");
    // Occupy the preferred name and the shorter fallbacks with unrelated Resources.
    for (index, length) in [0, 8, 16, 32].into_iter().enumerate() {
        let stem = if length == 0 {
            preferred.clone()
        } else {
            format!("{preferred}-{digest:.length$}")
        };
        let occupied = dir.join(stem);
        fs::create_dir_all(&occupied).unwrap();
        fs::write(
            occupied.join("NOTES.md"),
            format!("---\nid: existing-{index}\n---\nexisting notes\n"),
        )
        .unwrap();
    }

    run(&project, &["add", "es", "ingest_pipelines", "p"]);
    let stem = format!("{preferred}-{digest}");
    let document = fs::read_to_string(dir.join(&stem).join("NOTES.md")).unwrap();
    assert!(document.ends_with("notes"));
    let max_staging = format!(".{stem}.{}.taku.tmp", u32::MAX);
    let max_backup = format!("{stem}.{}.taku.previous", u32::MAX);
    assert!(max_staging.len() <= 255);
    assert!(max_backup.len() <= 255);
    assert_eq!(fs::read_dir(dir).unwrap().count(), 5);
}

#[test]
fn a_projected_resource_cannot_be_readopted_under_a_new_name_while_marked_for_deletion() {
    let api = Api::start(|_| json!({"p": {"id": "p", "name": "original", "content": "notes"}}));
    let project = project_at(&api.url);
    configure_projection(&project);
    let dir = project.path().join("es/ingest_pipelines");
    let add = ["add", "es", "ingest_pipelines", "p"];
    run(&project, &add);
    fs::rename(dir.join("original-p"), dir.join("renamed")).unwrap();
    run(&project, &["fetch", "es", "ingest_pipelines"]);
    run(&project, &["remove", "es", "ingest_pipelines", "p"]);
    assert!(dir.join("renamed.delete.yaml").is_file());
    let rejected = output(&project, &add);
    assert!(!rejected.status.success());
    assert!(String::from_utf8_lossy(&rejected.stderr).contains("pending Deletion Marker"));
    assert!(!dir.join("original-p").exists());
}
