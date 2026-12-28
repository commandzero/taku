#![cfg(test)]

use assert_cmd::Command;
use serde_json::Value;
use std::process::Command as StdCommand;
use tempfile::TempDir;

#[cfg(unix)]
#[path = "cli_app_source/concurrent_refresh.rs"]
mod concurrent_refresh;

fn git_init(path: &std::path::Path) {
    assert!(
        StdCommand::new("git")
            .args(["init", "-q"])
            .current_dir(path)
            .status()
            .unwrap()
            .success()
    );
    assert!(
        StdCommand::new("git")
            .args(["config", "user.email", "test@example.com"])
            .current_dir(path)
            .status()
            .unwrap()
            .success()
    );
    assert!(
        StdCommand::new("git")
            .args(["config", "user.name", "Test"])
            .current_dir(path)
            .status()
            .unwrap()
            .success()
    );
}
fn commit(path: &std::path::Path, message: &str) {
    assert!(
        StdCommand::new("git")
            .args(["add", "."])
            .current_dir(path)
            .status()
            .unwrap()
            .success()
    );
    assert!(
        StdCommand::new("git")
            .args(["commit", "-qm", message])
            .current_dir(path)
            .status()
            .unwrap()
            .success()
    );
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

fn run_failure(project: &TempDir, args: &[&str]) -> std::process::Output {
    let output = Command::cargo_bin("taku")
        .unwrap()
        .current_dir(project.path())
        .args(args)
        .output()
        .unwrap();
    assert!(output.status.code().is_some_and(|code| code != 0));
    output
}
fn manifest(name: &str, definition_version: &str) -> String {
    format!(
        r#"schema_version: 1
version: "{definition_version}"
application: {{ name: {name} }}
target_profile:
  headers: {{}}
version_endpoints:
  - {{ method: GET, path: /version, pointer: /version }}
"#
    )
}

fn catalog(name: &str, definition_version: &str) -> String {
    format!(
        r#"schema_version: 1
version: "{definition_version}"
application: {{ name: {name}, version: ">=9.0.0, <10.0.0" }}
resource_types:
  widgets:
    - id: {{ pointer: /id, scope: universal }}
      display_name: {{ pointer: /name, strategy: name }}
      operations:
        read: {{ method: GET, path: "/widgets/{{id}}" }}
        upsert: {{ method: PUT, path: "/widgets/{{id}}" }}
"#
    )
}

fn write_definition(path: &std::path::Path, name: &str, definition_version: &str) {
    std::fs::write(
        path.join("application.yaml"),
        manifest(name, definition_version),
    )
    .unwrap();
    std::fs::write(
        path.join("version-9.yaml"),
        catalog(name, definition_version),
    )
    .unwrap();
}

fn local_project() -> TempDir {
    let project = tempfile::tempdir().unwrap();
    git_init(project.path());
    run(
        &project,
        &["init", "--layout", "single", "--environment", "dev"],
    );
    project
}

fn git_source(version: &str) -> TempDir {
    let source = tempfile::tempdir().unwrap();
    git_init(source.path());
    let app = source.path().join("applications/custom");
    std::fs::create_dir_all(&app).unwrap();
    write_definition(&app, "custom", version);
    commit(source.path(), version);
    source
}

fn refresh_from(project: &TempDir, source: &TempDir) -> Value {
    run(
        project,
        &["app", "refresh", "--from", source.path().to_str().unwrap()],
    )
}

fn read_yaml(project: &TempDir, path: &str) -> Value {
    serde_yaml::from_slice(&std::fs::read(project.path().join(path)).unwrap()).unwrap()
}

const PROJECT_FILE: &str = ".taku/project.yaml";
const SOURCE_METADATA: &str = ".taku/cache/application-source/.source.yaml";
const SOURCE_LOCK: &str = ".taku/cache/application-source.lock";
const CACHED_APPLICATION: &str =
    ".taku/cache/application-source/applications/custom/application.yaml";
const INSTALLED_APPLICATION: &str = ".taku/applications/custom/application.yaml";

fn assert_failed_replacement_preserves_source(replacement: &std::path::Path, message: &str) {
    let source = git_source("1.0.0");
    let project = local_project();
    let previous = refresh_from(&project, &source);
    let previous_config = std::fs::read_to_string(project.path().join(PROJECT_FILE)).unwrap();
    let previous_metadata = read_yaml(&project, SOURCE_METADATA);

    let failed = run_failure(
        &project,
        &["app", "refresh", "--from", replacement.to_str().unwrap()],
    );

    assert!(String::from_utf8_lossy(&failed.stderr).contains(message));
    assert_eq!(
        std::fs::read_to_string(project.path().join(PROJECT_FILE)).unwrap(),
        previous_config
    );
    assert_eq!(read_yaml(&project, SOURCE_METADATA), previous_metadata);
    run(&project, &["install", "custom"]);
    let installed = read_yaml(&project, INSTALLED_APPLICATION);
    assert_eq!(installed["version"], "1.0.0");
    assert_eq!(
        installed["installation"]["source_identity"],
        previous["result"]["source"]
    );
    assert_eq!(
        installed["installation"]["revision"],
        previous["result"]["revision"]
    );
    assert_eq!(run(&project, &["app", "refresh"]), previous);
}

#[test]
fn refresh_from_preserves_previous_source_when_clone_fails() {
    let directory = tempfile::tempdir().unwrap();
    assert_failed_replacement_preserves_source(
        &directory.path().join("missing"),
        "failed to refresh Git Application Source",
    );
}

#[test]
fn refresh_from_preserves_previous_source_when_catalog_is_invalid() {
    let invalid = git_source("2.0.0");
    std::fs::write(
        invalid.path().join("applications/custom/version-9.yaml"),
        catalog("wrong-application", "2.0.0"),
    )
    .unwrap();
    commit(invalid.path(), "invalid catalog");
    assert_failed_replacement_preserves_source(
        invalid.path(),
        "Major Version Catalog identity wrong-application does not match custom",
    );
}

#[test]
fn listing_and_installing_from_a_legacy_cache_do_not_create_a_source_lock() {
    let source = git_source("1.0.0");
    let project = local_project();
    let refreshed = refresh_from(&project, &source);
    let lock = project.path().join(SOURCE_LOCK);
    std::fs::remove_file(&lock).unwrap();

    let listed = run(&project, &["app"]);
    assert!(
        listed["result"]
            .as_array()
            .unwrap()
            .iter()
            .any(|app| app["name"] == "custom")
    );
    run(&project, &["install", "custom"]);

    let installed = read_yaml(&project, INSTALLED_APPLICATION);
    assert_eq!(
        installed["installation"]["revision"],
        refreshed["result"]["revision"]
    );
    assert!(!lock.exists());
}

#[test]
fn refresh_from_replaces_the_configured_source_and_cache() {
    let source = git_source("1.0.0");
    let replacement = git_source("2.0.0");
    let project = local_project();
    run(
        &project,
        &[
            "install",
            "custom",
            "--from",
            source.path().to_str().unwrap(),
        ],
    );

    let refreshed = refresh_from(&project, &replacement);

    let location = replacement.path().to_str().unwrap();
    assert_eq!(
        read_yaml(&project, PROJECT_FILE)["application_source"]["location"],
        location
    );
    let metadata = read_yaml(&project, SOURCE_METADATA);
    assert_eq!(metadata["location"], location);
    assert_eq!(metadata["revision"], refreshed["result"]["revision"]);
    assert_eq!(read_yaml(&project, CACHED_APPLICATION)["version"], "2.0.0");
    assert_eq!(
        read_yaml(&project, INSTALLED_APPLICATION)["version"],
        "1.0.0"
    );
    assert_eq!(run(&project, &["app", "refresh"]), refreshed);

    run(&project, &["update", "custom", "--from", location]);
    let installed = read_yaml(&project, INSTALLED_APPLICATION);
    assert_eq!(installed["version"], "2.0.0");
    assert_eq!(installed["installation"]["source_identity"], location);
    assert_eq!(installed["installation"]["revision"], metadata["revision"]);
}

#[test]
fn refresh_install_and_update_use_an_explicit_git_source_without_implicit_refresh() {
    let source = tempfile::tempdir().unwrap();
    git_init(source.path());
    let app = source.path().join("applications/custom");
    std::fs::create_dir_all(&app).unwrap();
    write_definition(&app, "custom", "1.0.0");
    commit(source.path(), "v1");
    let project = tempfile::tempdir().unwrap();
    git_init(project.path());
    run(
        &project,
        &["init", "--layout", "single", "--environment", "dev"],
    );
    let path = project.path().join(".taku/project.yaml");
    let mut config: serde_yaml::Value =
        serde_yaml::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
    config["application_source"] =
        serde_yaml::from_str(&format!("location: {}\n", source.path().display())).unwrap();
    std::fs::write(&path, serde_yaml::to_string(&config).unwrap()).unwrap();
    run(&project, &["app", "refresh"]);
    let listed = run(&project, &["app"]);
    assert!(
        listed["result"]
            .as_array()
            .unwrap()
            .iter()
            .any(|item| item["name"] == "custom")
    );
    let installed = run(&project, &["install", "custom"]);
    assert_eq!(installed["result"][0]["source"], "git");
    let installed_path = project
        .path()
        .join(".taku/applications/custom/application.yaml");
    assert!(
        std::fs::read_to_string(&installed_path)
            .unwrap()
            .contains("revision:")
    );
    write_definition(&app, "custom", "2.0.0");
    commit(source.path(), "v2");
    let before = std::fs::read_to_string(&installed_path).unwrap();
    let listed = run(&project, &["app"]);
    let custom = listed["result"]
        .as_array()
        .unwrap()
        .iter()
        .find(|item| item["name"] == "custom")
        .unwrap();
    assert_eq!(custom["version"], ">=9.0.0, <10.0.0");
    assert_eq!(custom["definition_version"], "1.0.0");
    assert_eq!(std::fs::read_to_string(&installed_path).unwrap(), before);
    run(&project, &["app", "refresh"]);
    run(&project, &["update", "custom"]);
    assert!(
        std::fs::read_to_string(&installed_path)
            .unwrap()
            .contains("2.0.0")
    );
}

#[test]
fn multi_application_update_replaces_none_when_staging_one_candidate_fails() {
    let source = tempfile::tempdir().unwrap();
    git_init(source.path());
    for name in ["alpha", "beta"] {
        let app = source.path().join("applications").join(name);
        std::fs::create_dir_all(&app).unwrap();
        write_definition(&app, name, "1.0.0");
    }
    commit(source.path(), "v1");

    let project = tempfile::tempdir().unwrap();
    git_init(project.path());
    run(
        &project,
        &["init", "--layout", "single", "--environment", "dev"],
    );
    let path = project.path().join(".taku/project.yaml");
    let mut config: serde_yaml::Value =
        serde_yaml::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
    config["application_source"] =
        serde_yaml::from_str(&format!("location: {}\n", source.path().display())).unwrap();
    std::fs::write(&path, serde_yaml::to_string(&config).unwrap()).unwrap();
    run(&project, &["app", "refresh"]);
    run(&project, &["install", "alpha", "beta"]);

    for name in ["alpha", "beta"] {
        write_definition(
            &source.path().join("applications").join(name),
            name,
            "2.0.0",
        );
    }
    commit(source.path(), "v2");
    run(&project, &["app", "refresh"]);
    let alpha = project
        .path()
        .join(".taku/applications/alpha/version-9.yaml");
    let before = std::fs::read_to_string(&alpha).unwrap();
    std::fs::create_dir(project.path().join(".taku/applications.update.next")).unwrap();

    run_failure(&project, &["update"]);

    assert_eq!(std::fs::read_to_string(alpha).unwrap(), before);
}

#[test]
fn update_without_from_preserves_each_installed_git_source() {
    let source_a = tempfile::tempdir().unwrap();
    git_init(source_a.path());
    let app_a = source_a.path().join("applications/custom");
    std::fs::create_dir_all(&app_a).unwrap();
    write_definition(&app_a, "custom", "1.0.0");
    commit(source_a.path(), "source-a-v1");

    let source_b = tempfile::tempdir().unwrap();
    git_init(source_b.path());
    let app_b = source_b.path().join("applications/custom");
    std::fs::create_dir_all(&app_b).unwrap();
    write_definition(&app_b, "custom", "9.0.0");
    commit(source_b.path(), "source-b-v9");

    let project = tempfile::tempdir().unwrap();
    git_init(project.path());
    run(
        &project,
        &["init", "--layout", "single", "--environment", "dev"],
    );
    run(
        &project,
        &[
            "app",
            "refresh",
            "--from",
            source_a.path().to_str().unwrap(),
        ],
    );
    run(&project, &["install", "custom"]);

    write_definition(&app_a, "custom", "2.0.0");
    commit(source_a.path(), "source-a-v2");
    run(
        &project,
        &[
            "app",
            "refresh",
            "--from",
            source_b.path().to_str().unwrap(),
        ],
    );

    run(&project, &["update", "custom"]);

    let installed = std::fs::read_to_string(
        project
            .path()
            .join(".taku/applications/custom/application.yaml"),
    )
    .unwrap();
    assert!(installed.contains("2.0.0"));
    assert!(!installed.contains("9.0.0"));
    assert!(installed.contains(source_a.path().to_str().unwrap()));
}

#[test]
fn invalid_higher_precedence_cache_and_metadata_are_rejected() {
    let source = tempfile::tempdir().unwrap();
    git_init(source.path());
    let app = source.path().join("applications/custom");
    std::fs::create_dir_all(&app).unwrap();
    write_definition(&app, "custom", "1.0.0");
    commit(source.path(), "valid");
    let project = tempfile::tempdir().unwrap();
    git_init(project.path());
    run(
        &project,
        &["init", "--layout", "single", "--environment", "dev"],
    );
    run(
        &project,
        &["app", "refresh", "--from", source.path().to_str().unwrap()],
    );
    let cached = project
        .path()
        .join(".taku/cache/application-source/applications/custom/application.yaml");
    std::fs::write(&cached, "not: a valid application\n").unwrap();
    let listed = run_failure(&project, &["app"]);
    assert!(String::from_utf8_lossy(&listed.stderr).contains("invalid Application definition"));

    std::fs::write(&cached, manifest("custom", "1.0.0")).unwrap();
    let metadata = project
        .path()
        .join(".taku/cache/application-source/.source.yaml");
    let text = std::fs::read_to_string(&metadata).unwrap();
    std::fs::write(
        &metadata,
        text.replacen("schema_version: 1", "schema_version: 99", 1),
    )
    .unwrap();
    let installed = run_failure(&project, &["install", "custom"]);
    assert!(String::from_utf8_lossy(&installed.stderr).contains("schema version"));
}
