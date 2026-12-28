use super::{Fake, output, run, setup};
use serde_json::Value;
use std::fs;
use std::sync::atomic::Ordering;
use tempfile::TempDir;

const JOURNAL: &str = ".taku/journals/dev/push.yaml";
const JOURNAL_STAGING: &str = ".taku/journals/dev/push.next";
const CACHE: &str = ".taku/cache/dev/es/light.yaml";
const CACHE_STAGING: &str = ".taku/cache/dev/es/light.next";
const PUSH: &[&str] = &["push", "--untracked", "allow", "--uncommitted", "allow"];

#[test]
fn journal_write_failure_before_a_mutation_leaves_the_remote_untouched() {
    let fake = Fake::start(Some("/light/l1"));
    let project = setup(&fake, false, false);
    let args = push_args(&["es", "light", "l1"]);
    assert_eq!(output(&project, &args).status.code(), Some(4));

    fs::create_dir(project.path().join(JOURNAL_STAGING)).unwrap();
    let blocked = output(&project, &args);
    assert_eq!(blocked.status.code(), Some(4));
    let report: Value = serde_json::from_slice(&blocked.stdout).unwrap();
    assert_eq!(report["result"][0]["outcome"], "journal_persistence_failed");
    assert_eq!(fake.metrics.counts.lock().unwrap()["PUT /light/l1"], 1);
    fs::remove_dir(project.path().join(JOURNAL_STAGING)).unwrap();

    let retry = run(&project, &args);
    assert_eq!(retry["result"][0]["outcome"], "success");
    assert_eq!(fake.metrics.counts.lock().unwrap()["PUT /light/l1"], 2);
}

#[test]
fn cache_write_failure_reports_remote_success_and_blocks_replay() {
    let fake = Fake::start(None);
    let project = setup(&fake, false, false);
    let before = fs::read(project.path().join(CACHE)).unwrap();
    let args = push_args(&["es", "light", "l1"]);

    obstruct_persistence(&fake, &project, CACHE_STAGING);
    assert_persistence_failure(&project, &args, 1);
    assert_eq!(fs::read(project.path().join(CACHE)).unwrap(), before);
    fs::remove_dir(project.path().join(CACHE_STAGING)).unwrap();

    assert_replay_blocked(&fake, &project, &args, &["es/-/light/l1:write"]);
    let other_scope = push_args(&["es", "light", "l2"]);
    assert_replay_blocked(&fake, &project, &other_scope, &["es/-/light/l1:write"]);
    assert_eq!(fake.metrics.counts.lock().unwrap()["PUT /light/l1"], 1);
}

#[test]
fn journal_write_failure_requires_an_explicit_new_plan_even_with_a_current_cache() {
    let fake = Fake::start(None);
    let project = setup(&fake, false, false);
    fs::write(
        project.path().join("es/light/l1.json"),
        r#"{"_taku":{"id":"l1"},"name":"l1","value":1}"#,
    )
    .unwrap();
    let mut args = push_args(&["es", "light", "l1"]);

    obstruct_persistence(&fake, &project, JOURNAL_STAGING);
    assert_persistence_failure(&project, &args, 1);
    fs::remove_dir(project.path().join(JOURNAL_STAGING)).unwrap();
    assert_replay_blocked(&fake, &project, &args, &["es/-/light/l1:write"]);

    args.push("--new-plan");
    let recovered = run(&project, &args);
    assert_eq!(recovered["result"][0]["outcome"], "in_sync");
    assert_eq!(fake.metrics.counts.lock().unwrap()["PUT /light/l1"], 1);
    assert!(
        !fs::read_to_string(project.path().join(JOURNAL))
            .unwrap()
            .contains("in_flight")
    );
}

#[test]
fn batch_journal_failure_blocks_replay_for_every_member() {
    let fake = Fake::start(None);
    let project = setup(&fake, false, false);
    configure_light_upsert(
        &project,
        "path: /light, cardinality: many, bundle: {shape: list, format: json}, retry_safe: false",
    );
    let args = push_args(&["es", "light"]);

    obstruct_persistence(&fake, &project, JOURNAL_STAGING);
    assert_persistence_failure(&project, &args, 2);
    fs::remove_dir(project.path().join(JOURNAL_STAGING)).unwrap();

    assert_replay_blocked(
        &fake,
        &project,
        &args,
        &["es/-/light/l1:write", "es/-/light/l2:write"],
    );
    assert_eq!(fake.metrics.counts.lock().unwrap()["PUT /light"], 1);
}

#[test]
fn delete_journal_failure_blocks_replay_after_the_marker_was_consumed() {
    let fake = Fake::start(None);
    let project = setup(&fake, true, true);
    run(&project, &["remove", "es", "dependent", "d1"]);
    let args = push_args(&["es", "dependent", "d1"]);

    obstruct_persistence(&fake, &project, JOURNAL_STAGING);
    assert_persistence_failure(&project, &args, 1);
    fs::remove_dir(project.path().join(JOURNAL_STAGING)).unwrap();

    assert_replay_blocked(&fake, &project, &args, &["es/-/dependent/d1:delete"]);
    assert_eq!(
        fake.metrics.counts.lock().unwrap()["DELETE /dependent/d1"],
        1
    );
}

#[test]
fn confirmed_create_without_a_returned_identity_blocks_replay() {
    for operation in [
        PendingCreate::ResourceResponse,
        PendingCreate::StatusResponse,
    ] {
        let fake = Fake::start(None);
        let project = pending_create_project(&fake, operation, &["l1"]);
        let args = push_args(&["es", "light"]);

        assert_persistence_failure(&project, &args, 1);
        assert_replay_blocked(&fake, &project, &args, &["pending:es/light/l1.json:write"]);
        assert_eq!(fake.metrics.counts.lock().unwrap()["POST /light"], 1);
    }
}

#[test]
fn confirmed_pending_batch_keeps_every_member_in_flight() {
    let fake = Fake::start_malformed("/light");
    let project = pending_create_project(&fake, PendingCreate::Batch, &["l1", "l2"]);
    let args = push_args(&["es", "light"]);

    assert_persistence_failure(&project, &args, 2);
    assert_replay_blocked(
        &fake,
        &project,
        &args,
        &[
            "pending:es/light/l1.json:write",
            "pending:es/light/l2.json:write",
        ],
    );
    assert_eq!(fake.metrics.counts.lock().unwrap()["POST /light"], 1);
}

#[test]
fn canonical_save_failure_after_create_does_not_replay_the_post() {
    let fake = Fake::start(None);
    let project = pending_create_project(&fake, PendingCreate::IdentifiedResponse, &["l1"]);
    let args = push_args(&["es", "light"]);
    let canonical = project.path().join("es/light/l1.json");
    let pending = fs::read(&canonical).unwrap();

    obstruct_persistence(&fake, &project, "es/light/l1.taku.tmp");
    assert_persistence_failure(&project, &args, 1);
    assert_eq!(fs::read(&canonical).unwrap(), pending);
    fs::remove_dir(project.path().join("es/light/l1.taku.tmp")).unwrap();

    assert_replay_blocked(&fake, &project, &args, &["pending:es/light/l1.json:write"]);
    assert_eq!(
        fake.metrics.counts.lock().unwrap()["POST /identified-light"],
        1
    );
}

#[test]
fn malformed_successful_write_response_blocks_replay_and_keeps_independent_success() {
    let fake = Fake::start_malformed("/light/l2");
    let project = setup(&fake, false, false);

    let result = output(&project, PUSH);
    assert_eq!(result.status.code(), Some(4));
    let report: Value = serde_json::from_slice(&result.stdout).unwrap();
    assert_eq!(report["result"][0]["id"], "l1");
    assert_eq!(report["result"][0]["outcome"], "success");
    assert_eq!(report["result"][1]["id"], "l2");
    assert_eq!(
        report["result"][1]["outcome"],
        "remote_success_local_persistence_failed"
    );

    assert_replay_blocked(&fake, &project, PUSH, &["es/-/light/l2:write"]);
    let counts = fake.metrics.counts.lock().unwrap();
    assert_eq!(counts["PUT /light/l1"], 1);
    assert_eq!(counts["PUT /light/l2"], 1);
}

#[test]
fn unmappable_resource_count_preserves_observed_state_and_blocks_replay() {
    for response in [
        "",
        "{\"name\":\"l1\",\"value\":1}\n{\"name\":\"l1\",\"value\":2}\n",
    ] {
        let fake = Fake::start(None);
        let project = setup(&fake, false, false);
        configure_light_upsert(
            &project,
            r#"path: "/light/{id}", response: resource, unbundle: ndjson, retry_safe: false"#,
        );
        let args = push_args(&["es", "light", "l1"]);
        let before = fs::read(project.path().join(CACHE)).unwrap();
        *fake.metrics.successful_put_body_once.lock().unwrap() = Some(response.into());

        assert_persistence_failure(&project, &args, 1);
        assert_eq!(fs::read(project.path().join(CACHE)).unwrap(), before);
        assert_replay_blocked(&fake, &project, &args, &["es/-/light/l1:write"]);
        assert_eq!(fake.metrics.counts.lock().unwrap()["PUT /light/l1"], 1);
    }
}

#[test]
fn already_absent_delete_reports_journal_failure_without_sending_delete() {
    let fake = Fake::start(Some("/dependent/d1"));
    let project = setup(&fake, true, true);
    run(&project, &["remove", "es", "dependent", "d1"]);
    let args = push_args(&["es", "dependent", "d1"]);
    assert_eq!(output(&project, &args).status.code(), Some(4));

    fake.metrics.reads_absent.store(true, Ordering::SeqCst);
    fs::create_dir(project.path().join(JOURNAL_STAGING)).unwrap();
    let result = output(&project, &args);
    assert_eq!(result.status.code(), Some(4));
    let report: Value = serde_json::from_slice(&result.stdout).unwrap();
    assert_eq!(report["result"][0]["outcome"], "journal_persistence_failed");
    assert_eq!(
        fake.metrics.counts.lock().unwrap()["DELETE /dependent/d1"],
        1
    );
}

fn push_args<'a>(scope: &[&'a str]) -> Vec<&'a str> {
    let mut args = PUSH.to_vec();
    args.extend_from_slice(scope);
    args
}

fn obstruct_persistence(fake: &Fake, project: &TempDir, path: &str) {
    *fake.metrics.obstruct_persistence_once.lock().unwrap() = Some(project.path().join(path));
}

fn assert_persistence_failure(project: &TempDir, args: &[&str], expected: usize) {
    let first = output(project, args);
    assert_eq!(
        first.status.code(),
        Some(4),
        "{}",
        String::from_utf8_lossy(&first.stderr)
    );
    let report: Value = serde_json::from_slice(&first.stdout).unwrap();
    let results = report["result"].as_array().unwrap();
    assert_eq!(results.len(), expected, "{report}");
    assert!(
        results
            .iter()
            .all(|item| item["outcome"] == "remote_success_local_persistence_failed"),
        "{report}"
    );
}

fn assert_replay_blocked(fake: &Fake, project: &TempDir, args: &[&str], keys: &[&str]) {
    let before = fake.metrics.counts.lock().unwrap().clone();
    let retry = output(project, args);
    let error = String::from_utf8(retry.stderr).unwrap();
    assert_eq!(retry.status.code(), Some(2), "{error}");
    assert!(
        error.contains("reconcile with the Target before using --new-plan"),
        "{error}"
    );
    for key in keys {
        assert!(error.contains(key), "{error}");
    }
    assert_eq!(*fake.metrics.counts.lock().unwrap(), before);
}

fn configure_light_upsert(project: &TempDir, options: &str) {
    let path = project
        .path()
        .join(".taku/applications/elasticsearch/version-9.yaml");
    let definition = fs::read_to_string(&path).unwrap().replace(
        r#"path: "/light/{id}", response: resource, retry_safe: false"#,
        options,
    );
    fs::write(path, definition).unwrap();
    fs::remove_file(project.path().join(CACHE)).unwrap();
    fs::remove_file(project.path().join(".taku/baselines/dev/es.yaml")).unwrap();
    run(project, &["fetch"]);
}

#[derive(Clone, Copy)]
enum PendingCreate {
    IdentifiedResponse,
    ResourceResponse,
    StatusResponse,
    Batch,
}

fn pending_create_project(fake: &Fake, operation: PendingCreate, ids: &[&str]) -> TempDir {
    let project = setup(fake, false, false);
    let operation = match operation {
        PendingCreate::IdentifiedResponse => {
            "{ method: POST, path: /identified-light, response: resource }"
        }
        PendingCreate::ResourceResponse => "{ method: POST, path: /light, response: resource }",
        PendingCreate::StatusResponse => "{ method: POST, path: /light, response: status }",
        PendingCreate::Batch => {
            "{ method: POST, path: /light, cardinality: many, bundle: {shape: list, format: json} }"
        }
    };
    let definition = format!(
        r#"schema_version: 1
version: test-definition
application: {{ name: elasticsearch, version: ">=9.0.0, <10.0.0" }}
resource_types:
  light:
    - id: {{ pointer: /id, scope: target }}
      display_name: {{ pointer: /name, strategy: name }}
      write_intent: create
      operations:
        read: {{ method: GET, path: "/light/{{id}}" }}
        create: {operation}
"#
    );
    fs::write(
        project
            .path()
            .join(".taku/applications/elasticsearch/version-9.yaml"),
        definition,
    )
    .unwrap();
    let directory = project.path().join("es/light");
    fs::remove_dir_all(&directory).unwrap();
    fs::create_dir(&directory).unwrap();
    for id in ids {
        fs::write(
            directory.join(format!("{id}.json")),
            format!(r#"{{"name":"{id}"}}"#),
        )
        .unwrap();
    }
    fs::remove_file(project.path().join(CACHE)).unwrap();
    fs::remove_file(project.path().join(".taku/baselines/dev/es.yaml")).unwrap();
    fake.metrics.reads_absent.store(true, Ordering::SeqCst);
    run(&project, &["fetch", "es", "light"]);
    project
}
